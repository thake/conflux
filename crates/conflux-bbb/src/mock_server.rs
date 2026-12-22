//! In-process BigBlueButton 3.0+ GraphQL-over-WebSocket (`graphql-transport-ws`) mock server.
//!
//! Supports:
//! - Greenlight room join redirect (`GET /b/{slug}` -> `/html5client/?sessionToken=...`)
//! - `graphql-transport-ws` over `GET /graphql` (`connection_init` -> `connection_ack`)
//! - Waiting room (`WAIT` -> `ALLOW` or `DENY`), participant roster, public chat & typing
//! - Read-only presentation slide + `tldraw` v2 whiteboard annotations
//! - Full interactive **Breakout Rooms** (`breakoutRoomCreate`, `breakoutRoomRequestJoinUrl`,
//!   `breakoutRoomSetTime`, `breakoutRoomSendMessageToAll`, `breakoutRoomEndAll`).

use axum::Json;
use axum::Router;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::header;
use axum::response::{IntoResponse, Redirect};
use axum::routing::{get, post};
use base64::Engine as _;
use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use livekit_protocol as lk;
use prost::Message as ProstMessage;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{RwLock, broadcast};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BbbMockServerMode {
    /// BigBlueButton 3.0 with classic `bbb-webrtc-sfu` media bridge.
    #[default]
    V3Sfu,
    /// BigBlueButton 3.0 with single-room `user_current.livekit.livekitToken` LiveKit bridge.
    V3LiveKit,
    /// BigBlueButton 4.0 with hidden `<bbbVersion>` XML, plugin SDK `1.0.x`, and `livekitRooms`.
    V4LiveKit,
    /// Legacy BigBlueButton 2.7 (no GraphQL WebSocket; rejected by Conflux).
    Legacy2x,
}

#[derive(Debug, Clone)]
pub struct BbbMockConfig {
    pub lobby_delay: Duration,
    pub deny_lobby: bool,
    pub moderator: bool,
    pub include_initial_slide: bool,
    pub mode: BbbMockServerMode,
    /// When true, `/bbb-webrtc-sfu` returns an SFU error on `audio` `start` requests
    /// (simulating FreeSWITCH / audio-bridge failure so video-only degradation can be verified).
    pub fail_sfu_audio: bool,
    /// When set, `/bbb-webrtc-sfu` sends `stopSharing` after this delay once a `screenshare`
    /// sender starts (simulating presenter takeover / server-side screen-share interrupt).
    pub interrupt_screenshare_after: Option<Duration>,
    /// When true, the `user` GraphQL subscription emits duplicate rows for the same `userId`
    /// to verify roster deduplication.
    pub emit_duplicate_users: bool,
    /// When true, `/livekit/rtc` rejects WebSocket upgrades with HTTP 503 (simulating a
    /// LiveKit outage while BBB 4.0 GraphQL chat/polls/breakouts stay alive).
    pub fail_livekit_ws: bool,
    /// When set, drops the very first BBB 4.0 `/livekit/rtc` WebSocket connection after this delay
    /// to verify automatic LiveKit signaling reconnect inside `BbbBackend`.
    pub drop_first_livekit_after: Option<Duration>,
    /// When set, unpublishes the client's LiveKit ScreenShare track (and force-mutes audio)
    /// after this delay once a `TrackSource::ScreenShare` track is published.
    pub interrupt_livekit_screenshare_after: Option<Duration>,
    /// Optional TURN relay servers `(url, username, password)` advertised via `/bigbluebutton/api/stuns`
    /// (BBB 3.0 SFU) and `JoinResponse::ice_servers` (BBB 4.0 LiveKit).
    pub turn_servers: Vec<(String, String, String)>,
    /// When set, stops remote moderator `mod-1`'s webcam (`cam-1`) after this delay via `sub-users`.
    pub stop_remote_camera_after: Option<Duration>,
}

impl Default for BbbMockConfig {
    fn default() -> Self {
        Self {
            lobby_delay: Duration::from_millis(60),
            deny_lobby: false,
            moderator: true,
            include_initial_slide: true,
            mode: BbbMockServerMode::V3Sfu,
            fail_sfu_audio: false,
            interrupt_screenshare_after: None,
            emit_duplicate_users: false,
            fail_livekit_ws: false,
            drop_first_livekit_after: None,
            interrupt_livekit_screenshare_after: None,
            turn_servers: Vec::new(),
            stop_remote_camera_after: None,
        }
    }
}

struct MockRoomState {
    base_url: String,
    config: BbbMockConfig,
    messages: Vec<Value>,
    breakout_rooms: Vec<Value>,
    broadcasts: Vec<String>,
    received_offers: Vec<String>,
    active_poll: Option<Value>,
    change_tx: broadcast::Sender<()>,
    drop_ws_tx: broadcast::Sender<()>,
    livekit_conn_count: usize,
    subscribed_ops: Vec<String>,
    chat_last_seen_calls: Vec<String>,
    stuns_requests: usize,
    livekit_head_probes: usize,
}

pub struct RunningBbbMockServer {
    pub addr: SocketAddr,
    pub base_url: String,
    state: Arc<RwLock<MockRoomState>>,
    handle: tokio::task::JoinHandle<()>,
}

impl RunningBbbMockServer {
    pub fn greenlight_url(&self) -> String {
        format!("{}/b/demo-room-30", self.base_url)
    }

    pub fn direct_url(&self, token: &str) -> String {
        format!("{}/html5client/?sessionToken={token}", self.base_url)
    }

    pub async fn breakout_broadcasts(&self) -> Vec<String> {
        self.state.read().await.broadcasts.clone()
    }

    pub async fn received_offers(&self) -> Vec<String> {
        self.state.read().await.received_offers.clone()
    }

    pub async fn subscribed_ops(&self) -> Vec<String> {
        self.state.read().await.subscribed_ops.clone()
    }

    pub async fn chat_last_seen_calls(&self) -> Vec<String> {
        self.state.read().await.chat_last_seen_calls.clone()
    }

    pub async fn stuns_requests(&self) -> usize {
        self.state.read().await.stuns_requests
    }

    pub async fn livekit_head_probes(&self) -> usize {
        self.state.read().await.livekit_head_probes
    }

    /// Simulates a sudden server/network interrupt by dropping active GraphQL WebSocket connections.
    pub async fn simulate_graphql_interrupt(&self) {
        let _ = self.state.read().await.drop_ws_tx.send(());
    }

    pub fn shutdown(self) {
        self.handle.abort();
    }
}

pub async fn start_bbb_mock_server(
    bind_addr: SocketAddr,
    config: BbbMockConfig,
) -> std::io::Result<RunningBbbMockServer> {
    let listener = TcpListener::bind(bind_addr).await?;
    let addr = listener.local_addr()?;
    let base_url = format!("http://{addr}");
    let (change_tx, _) = broadcast::channel(64);
    let (drop_ws_tx, _) = broadcast::channel(16);

    let state = Arc::new(RwLock::new(MockRoomState {
        base_url: base_url.clone(),
        config,
        messages: Vec::new(),
        breakout_rooms: Vec::new(),
        broadcasts: Vec::new(),
        received_offers: Vec::new(),
        active_poll: None,
        change_tx,
        drop_ws_tx,
        livekit_conn_count: 0,
        subscribed_ops: Vec::new(),
        chat_last_seen_calls: Vec::new(),
        stuns_requests: 0,
        livekit_head_probes: 0,
    }));

    let app = Router::new()
        .route("/bigbluebutton/api", get(serve_bbb_api_xml))
        .route("/bigbluebutton/api/stuns", get(serve_bbb_stuns_json))
        .route("/livekit", axum::routing::head(serve_livekit_head))
        .route("/livekit/", axum::routing::head(serve_livekit_head))
        .route("/b/{slug}", get(greenlight_redirect))
        .route("/rooms/{slug}/join", get(|| async { "Greenlight v3 Room" }))
        .route("/api/v1/rooms/{slug}/join.json", post(greenlight_v3_join))
        .route(
            "/html5client/",
            get(|| async { "BigBlueButton 3.0+ HTML5" }),
        )
        .route("/slides/1.svg", get(serve_demo_slide_svg))
        .route("/graphql", get(graphql_ws_handler))
        .route("/bbb-webrtc-sfu", get(sfu_ws_handler))
        .route("/livekit/rtc", get(livekit_ws_handler))
        .with_state(Arc::clone(&state));

    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    Ok(RunningBbbMockServer {
        addr,
        base_url,
        state,
        handle,
    })
}

async fn serve_bbb_api_xml(State(state): State<Arc<RwLock<MockRoomState>>>) -> impl IntoResponse {
    let s = state.read().await;
    let ws_base = s.base_url.replacen("http://", "ws://", 1);
    let xml = match s.config.mode {
        BbbMockServerMode::V3Sfu | BbbMockServerMode::V3LiveKit => format!(
            "<response><returncode>SUCCESS</returncode><version>2.0</version><apiVersion>2.0</apiVersion><bbbVersion>3.0.12</bbbVersion><html5PluginSdkVersion>0.0.85</html5PluginSdkVersion><graphqlWebsocketUrl>{ws_base}/graphql</graphqlWebsocketUrl></response>"
        ),
        BbbMockServerMode::V4LiveKit => format!(
            "<response><returncode>SUCCESS</returncode><version>2.0</version><apiVersion>2.0</apiVersion><bbbVersion></bbbVersion><html5PluginSdkVersion>1.0.0-beta.3</html5PluginSdkVersion><graphqlWebsocketUrl>{ws_base}/graphql</graphqlWebsocketUrl></response>"
        ),
        BbbMockServerMode::Legacy2x => {
            "<response><returncode>SUCCESS</returncode><version>2.0</version><apiVersion>2.0</apiVersion><bbbVersion>2.7.14</bbbVersion></response>".to_string()
        }
    };
    ([(header::CONTENT_TYPE, "application/xml")], xml)
}

async fn serve_livekit_head(
    State(state): State<Arc<RwLock<MockRoomState>>>,
) -> impl IntoResponse {
    state.write().await.livekit_head_probes += 1;
    axum::http::StatusCode::OK
}

async fn serve_bbb_stuns_json(
    State(state): State<Arc<RwLock<MockRoomState>>>,
) -> impl IntoResponse {
    state.write().await.stuns_requests += 1;
    let s = state.read().await;
    let turn_arr: Vec<Value> = s
        .config
        .turn_servers
        .iter()
        .map(|(url, user, pass)| {
            json!({
                "url": url,
                "username": user,
                "password": pass,
            })
        })
        .collect();
    Json(json!({
        "stunServers": [],
        "turnServers": turn_arr,
    }))
}

fn make_mock_livekit_jwt(bridge: &str) -> String {
    let payload = json!({
        "metadata": json!({
            "bbb_audioBridge": bridge,
            "bbb_cameraBridge": bridge,
            "bbb_screenShareBridge": bridge,
            "bbb_roomPurpose": "primary"
        }).to_string(),
        "sub": "w_mockuser",
        "video": { "room": "demo-room-lk", "roomJoin": true }
    });
    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(serde_json::to_vec(&payload).unwrap_or_default());
    format!("eyJhbGciOiJIUzI1NiJ9.{b64}.mock-sig")
}

async fn livekit_ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<RwLock<MockRoomState>>>,
) -> impl IntoResponse {
    let (fail_ws, conn_num) = {
        let mut s = state.write().await;
        let fail = s.config.fail_livekit_ws;
        let n = s.livekit_conn_count;
        s.livekit_conn_count += 1;
        (fail, n)
    };
    if fail_ws {
        return (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "LiveKit media server unavailable",
        )
            .into_response();
    }
    ws.on_upgrade(move |socket| handle_livekit_ws(socket, state, conn_num))
        .into_response()
}

async fn handle_livekit_ws(socket: WebSocket, state: Arc<RwLock<MockRoomState>>, conn_num: usize) {
    let cfg = state.read().await.config.clone();
    let (mut sink, mut stream) = socket.split();
    let ice_servers: Vec<lk::IceServer> = cfg
        .turn_servers
        .iter()
        .map(|(url, user, pass)| lk::IceServer {
            urls: vec![url.clone()],
            username: user.clone(),
            credential: pass.clone(),
        })
        .collect();
    let join_resp = lk::SignalResponse {
        message: Some(lk::signal_response::Message::Join(lk::JoinResponse {
            room: Some(lk::Room {
                sid: "RM_mock_bbb4".into(),
                name: "demo-room-lk".into(),
                ..Default::default()
            }),
            participant: Some(lk::ParticipantInfo {
                sid: "PA_local_1".into(),
                identity: "w_mockuser".into(),
                name: "Conflux Guest".into(),
                ..Default::default()
            }),
            other_participants: vec![lk::ParticipantInfo {
                sid: "PA_mod_1".into(),
                identity: "mod-1".into(),
                name: "Prof. Ada Lovelace".into(),
                tracks: vec![lk::TrackInfo {
                    sid: "TR_audio_mod".into(),
                    r#type: lk::TrackType::Audio as i32,
                    name: "microphone".into(),
                    source: lk::TrackSource::Microphone as i32,
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ice_servers,
            server_version: "1.9.1".into(),
            subscriber_primary: true,
            ping_interval: 15,
            ping_timeout: 30,
            ..Default::default()
        })),
    };
    let _ = sink
        .send(Message::Binary(join_resp.encode_to_vec().into()))
        .await;

    let drop_timer: Option<std::pin::Pin<Box<tokio::time::Sleep>>> = if conn_num == 0 {
        cfg.drop_first_livekit_after
            .map(|d| Box::pin(tokio::time::sleep(d)))
    } else {
        None
    };
    let mut drop_timer = drop_timer;
    let mut audio_sid: Option<String> = None;
    let mut pending_ss_interrupt_sid: Option<String> = None;

    loop {
        let next_msg = if let Some(ref mut timer) = drop_timer {
            tokio::select! {
                _ = timer.as_mut() => {
                    let _ = sink.close().await;
                    return;
                }
                m = stream.next() => m,
            }
        } else {
            stream.next().await
        };
        let Some(Ok(msg)) = next_msg else { break };
        let Message::Binary(bin) = msg else { continue };
        let Ok(req) = lk::SignalRequest::decode(bin.as_ref()) else {
            continue;
        };
        let Some(inner) = req.message else { continue };
        match inner {
            lk::signal_request::Message::PingReq(p) => {
                let pong = lk::SignalResponse {
                    message: Some(lk::signal_response::Message::PongResp(lk::Pong {
                        last_ping_timestamp: p.timestamp,
                        timestamp: p.timestamp + 1,
                    })),
                };
                let _ = sink
                    .send(Message::Binary(pong.encode_to_vec().into()))
                    .await;
            }
            lk::signal_request::Message::AddTrack(at) => {
                let sid = format!("TR_{}", &Uuid::new_v4().to_string()[..8]);
                if at.r#type == lk::TrackType::Audio as i32 {
                    audio_sid = Some(sid.clone());
                }
                if at.source == lk::TrackSource::ScreenShare as i32
                    && cfg.interrupt_livekit_screenshare_after.is_some()
                {
                    pending_ss_interrupt_sid = Some(sid.clone());
                }
                let pub_resp = lk::SignalResponse {
                    message: Some(lk::signal_response::Message::TrackPublished(
                        lk::TrackPublishedResponse {
                            cid: at.cid.clone(),
                            track: Some(lk::TrackInfo {
                                sid,
                                name: at.name,
                                r#type: at.r#type,
                                source: at.source,
                                width: at.width,
                                height: at.height,
                                muted: at.muted,
                                ..Default::default()
                            }),
                        },
                    )),
                };
                let _ = sink
                    .send(Message::Binary(pub_resp.encode_to_vec().into()))
                    .await;
            }
            lk::signal_request::Message::Offer(offer) => {
                state.write().await.received_offers.push(offer.sdp.clone());
                let answer_sdp: String = offer
                    .sdp
                    .lines()
                    .map(|raw| {
                        let l = raw.trim_end();
                        if l == "a=setup:actpass" {
                            "a=setup:active".to_string()
                        } else if l == "a=sendonly" {
                            "a=recvonly".to_string()
                        } else if let Some(rest) = l.strip_prefix("a=rid:")
                            && let Some(id) = rest.strip_suffix(" send")
                        {
                            format!("a=rid:{id} recv")
                        } else if let Some(rest) = l.strip_prefix("a=simulcast:send ") {
                            format!("a=simulcast:recv {rest}")
                        } else {
                            l.to_string()
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\r\n")
                    + "\r\n";
                let ans = lk::SignalResponse {
                    message: Some(lk::signal_response::Message::Answer(
                        lk::SessionDescription {
                            r#type: "answer".into(),
                            sdp: answer_sdp,
                            id: offer.id,
                            mid_to_track_id: HashMap::new(),
                        },
                    )),
                };
                let _ = sink.send(Message::Binary(ans.encode_to_vec().into())).await;
                if let Some(ss_sid) = pending_ss_interrupt_sid.take()
                    && let Some(delay) = cfg.interrupt_livekit_screenshare_after
                {
                    tokio::time::sleep(delay).await;
                    if let Some(ref asid) = audio_sid {
                        let mute_resp = lk::SignalResponse {
                            message: Some(lk::signal_response::Message::Mute(
                                lk::MuteTrackRequest {
                                    sid: asid.clone(),
                                    muted: true,
                                },
                            )),
                        };
                        let _ = sink
                            .send(Message::Binary(mute_resp.encode_to_vec().into()))
                            .await;
                    }
                    let unpub_resp = lk::SignalResponse {
                        message: Some(lk::signal_response::Message::TrackUnpublished(
                            lk::TrackUnpublishedResponse { track_sid: ss_sid },
                        )),
                    };
                    let _ = sink
                        .send(Message::Binary(unpub_resp.encode_to_vec().into()))
                        .await;
                }
            }
            lk::signal_request::Message::Leave(_) => break,
            _ => {}
        }
    }
}

async fn serve_demo_slide_svg() -> impl IntoResponse {
    const SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="1280" height="720" viewBox="0 0 1280 720">
  <rect width="1280" height="720" fill="#f8fafc"/>
  <rect x="0" y="0" width="1280" height="92" fill="#1e293b"/>
  <text x="48" y="58" font-family="Sans" font-size="34" font-weight="bold" fill="#f8fafc">Conflux — Multi-Protocol Architecture</text>
  <rect x="64" y="140" width="520" height="480" rx="14" fill="#ffffff" stroke="#cbd5e1" stroke-width="2"/>
  <text x="96" y="196" font-family="Sans" font-size="26" font-weight="bold" fill="#0f172a">Supported Backends</text>
  <text x="96" y="254" font-family="Sans" font-size="22" fill="#334155">• Skype for Business 2019 (UCWA + ICE + SRTP)</text>
  <text x="96" y="302" font-family="Sans" font-size="22" fill="#334155">• BigBlueButton 3.0+ (GraphQL WS + WebRTC)</text>
  <text x="96" y="350" font-family="Sans" font-size="22" fill="#334155">• Capability-driven Breakouts &amp; Whiteboard</text>
  <rect x="640" y="140" width="576" height="480" rx="14" fill="#ffffff" stroke="#cbd5e1" stroke-width="2"/>
  <text x="676" y="196" font-family="Sans" font-size="26" font-weight="bold" fill="#0f172a">Media Pipeline</text>
  <rect x="688" y="420" width="90" height="150" rx="6" fill="#3b82f6"/>
  <rect x="818" y="340" width="90" height="230" rx="6" fill="#10b981"/>
  <rect x="948" y="260" width="90" height="310" rx="6" fill="#8b5cf6"/>
  <rect x="1078" y="300" width="90" height="270" rx="6" fill="#f59e0b"/>
</svg>"##;
    ([(header::CONTENT_TYPE, "image/svg+xml")], SVG)
}

async fn sfu_ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<RwLock<MockRoomState>>>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_sfu_ws(socket, state))
}

async fn handle_sfu_ws(socket: WebSocket, state: Arc<RwLock<MockRoomState>>) {
    let cfg = state.read().await.config.clone();
    let (mut sink, mut stream) = socket.split();
    while let Some(Ok(msg)) = stream.next().await {
        if let Message::Text(txt) = msg
            && let Ok(v) = serde_json::from_str::<Value>(&txt)
        {
            match v.get("id").and_then(Value::as_str).unwrap_or("") {
                "ping" => {
                    let _ = sink
                        .send(Message::Text(json!({ "id": "pong" }).to_string().into()))
                        .await;
                }
                "start" => {
                    let media_type = v.get("type").and_then(Value::as_str).unwrap_or("audio");
                    if media_type == "audio" && cfg.fail_sfu_audio {
                        let _ = sink
                            .send(Message::Text(
                                json!({
                                    "id": "error",
                                    "type": "audio",
                                    "code": 2200,
                                    "reason": "MEDIA_SERVER_GENERIC_ERROR",
                                })
                                .to_string()
                                .into(),
                            ))
                            .await;
                        continue;
                    }
                    let sdp_offer = v.get("sdpOffer").and_then(Value::as_str).unwrap_or("");
                    if !sdp_offer.is_empty() {
                        state
                            .write()
                            .await
                            .received_offers
                            .push(sdp_offer.to_string());
                    }
                    let sdp_answer = if sdp_offer.is_empty() {
                        // Server-offered BBB 3.0 fullaudio / video viewer SDP offer
                        let (m_line, rtpmap, dir) = if media_type == "audio" {
                            (
                                "m=audio 9 UDP/TLS/RTP/SAVPF 111",
                                "a=rtpmap:111 opus/48000/2\r\na=fmtp:111 minptime=10;useinbandfec=1",
                                "a=sendrecv",
                            )
                        } else {
                            (
                                "m=video 9 UDP/TLS/RTP/SAVPF 96",
                                "a=rtpmap:96 VP8/90000",
                                "a=sendonly",
                            )
                        };
                        format!(
                            "v=0\r\n\
                             o=mediasoup-mock 10000 1 IN IP4 127.0.0.1\r\n\
                             s=-\r\n\
                             t=0 0\r\n\
                             a=ice-lite\r\n\
                             a=group:BUNDLE 0\r\n\
                             a=msid-semantic: WMS *\r\n\
                             {m_line}\r\n\
                             c=IN IP4 127.0.0.1\r\n\
                             a=mid:0\r\n\
                             a=ice-ufrag:mockufrag\r\n\
                             a=ice-pwd:mockpassword123456789012\r\n\
                             a=fingerprint:sha-256 00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF\r\n\
                             a=setup:actpass\r\n\
                             {dir}\r\n\
                             a=rtcp-mux\r\n\
                             {rtpmap}\r\n"
                        )
                    } else {
                        // Client-offered: echo a valid mock WebRTC answer SDP preserving media sections
                        sdp_offer.replace("a=setup:actpass", "a=setup:active")
                    };
                    let _ = sink
                        .send(Message::Text(
                            json!({
                                "id": "startResponse",
                                "type": media_type,
                                "response": "accepted",
                                "sdpAnswer": sdp_answer,
                            })
                            .to_string()
                            .into(),
                        ))
                        .await;
                    if !sdp_offer.is_empty() {
                        let _ = sink
                            .send(Message::Text(
                                json!({
                                    "id": "playStart",
                                    "type": media_type,
                                })
                                .to_string()
                                .into(),
                            ))
                            .await;
                        if media_type == "screenshare"
                            && let Some(delay) = cfg.interrupt_screenshare_after
                        {
                            tokio::time::sleep(delay).await;
                            let _ = sink
                                .send(Message::Text(
                                    json!({
                                        "id": "stopSharing",
                                        "type": "screenshare",
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await;
                        }
                    }
                }
                "subscriberAnswer" => {
                    let media_type = v.get("type").and_then(Value::as_str).unwrap_or("audio");
                    let ack = if media_type == "audio" {
                        json!({
                            "type": "audio",
                            "id": "webRTCAudioSuccess",
                            "success": "MEDIA_FLOWING",
                        })
                    } else {
                        json!({
                            "type": media_type,
                            "id": "playStart",
                        })
                    };
                    let _ = sink.send(Message::Text(ack.to_string().into())).await;
                }
                "stop" => break,
                _ => {}
            }
        }
    }
}

async fn greenlight_redirect(
    State(state): State<Arc<RwLock<MockRoomState>>>,
    Path(slug): Path<String>,
) -> impl IntoResponse {
    let base = state.read().await.base_url.clone();
    let tok = format!("tok-{slug}-{}", Uuid::new_v4());
    Redirect::temporary(&format!("{base}/html5client/?sessionToken={tok}"))
}

async fn greenlight_v3_join(
    State(state): State<Arc<RwLock<MockRoomState>>>,
    Path(slug): Path<String>,
) -> impl IntoResponse {
    let base = state.read().await.base_url.clone();
    let tok = format!("tok-gl3-{slug}-{}", Uuid::new_v4());
    Json(json!({
        "data": {
            "joinUrl": format!("{base}/html5client/?sessionToken={tok}")
        }
    }))
}

async fn graphql_ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<RwLock<MockRoomState>>>,
) -> impl IntoResponse {
    ws.protocols(["graphql-transport-ws"])
        .on_upgrade(move |socket| handle_ws(socket, state))
        .into_response()
        .tap_header()
}

trait TapHeader {
    fn tap_header(self) -> Self;
}
impl TapHeader for axum::response::Response {
    fn tap_header(mut self) -> Self {
        let _ = self.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        );
        self
    }
}

async fn handle_ws(socket: WebSocket, state: Arc<RwLock<MockRoomState>>) {
    let (mut sink, mut stream) = socket.split();
    let (mut change_rx, mut drop_ws_rx) = {
        let s = state.read().await;
        (s.change_tx.subscribe(), s.drop_ws_tx.subscribe())
    };
    let user_id = format!("w_{}", &Uuid::new_v4().to_string()[..8]);
    let mut display_name = "BBB Guest".to_string();

    // Wait for connection_init
    while let Some(Ok(msg)) = stream.next().await {
        if let Message::Text(txt) = msg
            && let Ok(v) = serde_json::from_str::<Value>(&txt)
            && v.get("type").and_then(Value::as_str) == Some("connection_init")
        {
            if let Some(n) = v
                .pointer("/payload/headers/X-ClientName")
                .and_then(Value::as_str)
            {
                display_name = n.to_string();
            }
            let _ = sink
                .send(Message::Text(
                    json!({ "type": "connection_ack" }).to_string().into(),
                ))
                .await;
            break;
        }
    }

    let (cfg, base_url) = {
        let s = state.read().await;
        (s.config.clone(), s.base_url.clone())
    };
    let role = if cfg.moderator { "MODERATOR" } else { "VIEWER" };

    // Emit initial WAIT state, then ALLOW / DENY after lobby_delay
    let wait_msg = json!({
        "id": "sub-user-current",
        "type": "next",
        "payload": {
            "data": {
                "user_current": [{
                    "userId": user_id,
                    "name": display_name,
                    "role": role,
                    "guestStatus": "WAIT",
                    "loggedOut": false,
                    "presenter": cfg.moderator
                }]
            }
        }
    });
    let _ = sink.send(Message::Text(wait_msg.to_string().into())).await;

    let (admit_tx, mut admit_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        tokio::time::sleep(cfg.lobby_delay).await;
        let _ = admit_tx.send(());
    });

    let (stop_cam_tx, mut stop_cam_rx) = tokio::sync::oneshot::channel::<()>();
    if let Some(delay) = cfg.stop_remote_camera_after {
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let _ = stop_cam_tx.send(());
        });
    } else {
        std::mem::forget(stop_cam_tx);
    }

    let mut admitted = false;
    let mut cam_stopped = false;

    loop {
        tokio::select! {
            Ok(()) = drop_ws_rx.recv() => {
                let _ = sink.close().await;
                break;
            }
            Ok(()) = &mut admit_rx, if !admitted => {
                admitted = true;
                let status = if cfg.deny_lobby { "DENY" } else { "ALLOW" };
                let _ = sink.send(Message::Text(json!({
                    "id": "sub-user-current",
                    "type": "next",
                    "payload": {
                        "data": {
                            "user_current": [{
                                "userId": user_id,
                                "name": display_name,
                                "role": role,
                                "guestStatus": status,
                                "loggedOut": false,
                                "presenter": cfg.moderator
                            }]
                        }
                    }
                }).to_string().into())).await;

                if !cfg.deny_lobby {
                    // Push initial roster (optionally with duplicate userId entries to test deduplication)
                    let mut users_payload = vec![
                        json!({
                            "userId": "mod-1",
                            "name": "Prof. Ada Lovelace",
                            "role": "MODERATOR",
                            "presenter": true,
                            "raiseHand": false,
                            "voice": { "muted": false },
                            "cameras": [{ "streamId": "cam-1" }]
                        }),
                        json!({
                            "userId": user_id,
                            "name": display_name,
                            "role": role,
                            "presenter": cfg.moderator,
                            "raiseHand": false,
                            "voice": { "muted": true },
                            "cameras": []
                        }),
                    ];
                    if cfg.emit_duplicate_users {
                        users_payload.push(users_payload[0].clone());
                        users_payload.push(users_payload[1].clone());
                    }
                    let _ = sink.send(Message::Text(json!({
                        "id": "sub-users",
                        "type": "next",
                        "payload": {
                            "data": {
                                "user": users_payload
                            }
                        }
                    }).to_string().into())).await;
                    if cfg.stop_remote_camera_after.is_some() {
                        let _ = sink.send(Message::Text(json!({
                            "id": "sub-cameras",
                            "type": "next",
                            "payload": {
                                "data": {
                                    "user_camera": [{
                                        "streamId": "cam-1",
                                        "userId": "mod-1",
                                        "user": { "name": "Prof. Ada Lovelace" }
                                    }]
                                }
                            }
                        }).to_string().into())).await;
                    }

                    // Push initial read-only presentation slide + tldraw v2 annotations
                    if cfg.include_initial_slide {
                        let _ = sink.send(Message::Text(json!({
                            "id": "sub-pres",
                            "type": "next",
                            "payload": {
                                "data": {
                                    "pres_page_curr": [{
                                        "presentationId": "pres-q4",
                                        "presentationName": "Architecture Slides.pdf",
                                        "num": 1,
                                        "totalPages": 5,
                                        "svgUrl": "/slides/1.svg",
                                        "width": 1280.0,
                                        "height": 720.0
                                    }]
                                }
                            }
                        }).to_string().into())).await;
                        let _ = sink.send(Message::Text(json!({
                            "id": "sub-wb",
                            "type": "next",
                            "payload": {
                                "data": {
                                    "pres_annotation_curr": [
                                        {
                                            "annotationId": "wb-1",
                                            "annotationInfo": {
                                                "type": "geo",
                                                "x": 120.0,
                                                "y": 140.0,
                                                "props": { "geo": "rectangle", "w": 360.0, "h": 180.0, "color": "blue", "size": "m" }
                                            }
                                        },
                                        {
                                            "annotationId": "wb-2",
                                            "annotationInfo": {
                                                "type": "text",
                                                "x": 160.0,
                                                "y": 210.0,
                                                "props": { "text": "BBB 3.0 Read-Only Whiteboard", "color": "red", "size": "l" }
                                            }
                                        }
                                    ]
                                }
                            }
                        }).to_string().into())).await;
                    }
                }
            }
            Ok(()) = &mut stop_cam_rx, if admitted && !cam_stopped => {
                cam_stopped = true;
                let _ = sink.send(Message::Text(json!({
                    "id": "sub-cameras",
                    "type": "next",
                    "payload": {
                        "data": {
                            "user_camera": []
                        }
                    }
                }).to_string().into())).await;
            }
            Ok(()) = change_rx.recv() => {
                let (msgs, rooms, poll) = {
                    let s = state.read().await;
                    (s.messages.clone(), s.breakout_rooms.clone(), s.active_poll.clone())
                };
                let _ = sink.send(Message::Text(json!({
                    "id": "sub-chat",
                    "type": "next",
                    "payload": { "data": { "chat_message_public": msgs } }
                }).to_string().into())).await;
                let _ = sink.send(Message::Text(json!({
                    "id": "sub-breakouts",
                    "type": "next",
                    "payload": { "data": { "breakoutRoom": rooms } }
                }).to_string().into())).await;
                let poll_arr: Vec<Value> = poll.into_iter().collect();
                let _ = sink.send(Message::Text(json!({
                    "id": "sub-poll",
                    "type": "next",
                    "payload": { "data": { "poll": poll_arr } }
                }).to_string().into())).await;
            }
            incoming = stream.next() => {
                match incoming {
                    Some(Ok(Message::Text(txt))) => {
                        let Ok(v) = serde_json::from_str::<Value>(&txt) else { continue; };
                        let id = v.get("id").and_then(Value::as_str).unwrap_or("").to_string();
                        let query = v.pointer("/payload/query").and_then(Value::as_str).unwrap_or("");
                        let op_name = v.pointer("/payload/operationName").and_then(Value::as_str).unwrap_or("");
                        let vars = v.pointer("/payload/variables").cloned().unwrap_or(json!({}));
                        if !op_name.is_empty() {
                            state.write().await.subscribed_ops.push(op_name.to_string());
                        }

                        if query.contains("livekitRooms") {
                            if cfg.mode == BbbMockServerMode::V4LiveKit {
                                let jwt = make_mock_livekit_jwt("livekit");
                                let _ = sink.send(Message::Text(json!({
                                    "id": id,
                                    "type": "next",
                                    "payload": {
                                        "data": {
                                            "user_current": [{
                                                "livekitRooms": [{
                                                    "roomName": "demo-room-lk",
                                                    "purpose": "primary",
                                                    "token": jwt
                                                }]
                                            }]
                                        }
                                    }
                                }).to_string().into())).await;
                            } else {
                                let _ = sink.send(Message::Text(json!({
                                    "id": id,
                                    "type": "error",
                                    "payload": [{ "message": "field 'livekitRooms' not found in type: 'user_current'" }]
                                }).to_string().into())).await;
                            }
                        } else if query.contains("livekitToken") {
                            if cfg.mode == BbbMockServerMode::V3LiveKit {
                                let jwt = make_mock_livekit_jwt("livekit");
                                let _ = sink.send(Message::Text(json!({
                                    "id": id,
                                    "type": "next",
                                    "payload": {
                                        "data": {
                                            "user_current": [{
                                                "livekit": { "livekitToken": jwt }
                                            }]
                                        }
                                    }
                                }).to_string().into())).await;
                            } else {
                                let _ = sink.send(Message::Text(json!({
                                    "id": id,
                                    "type": "next",
                                    "payload": {
                                        "data": {
                                            "user_current": [{ "livekit": null }]
                                        }
                                    }
                                }).to_string().into())).await;
                            }
                        } else if query.contains("meeting_clientSettings") {
                            let ws_lk = format!("{}/livekit", base_url.replacen("http://", "ws://", 1));
                            let ver = match cfg.mode {
                                BbbMockServerMode::V4LiveKit => "4.0.7",
                                _ => "3.0.12",
                            };
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": {
                                    "data": {
                                        "meeting_clientSettings": [{
                                            "clientSettingsJson": {
                                                "public": {
                                                    "app": { "bbbServerVersion": ver },
                                                    "media": { "livekit": { "url": ws_lk } }
                                                }
                                            }
                                        }]
                                    }
                                }
                            }).to_string().into())).await;
                        } else if query.contains("audioBridge") {
                            let bridge = match cfg.mode {
                                BbbMockServerMode::V4LiveKit | BbbMockServerMode::V3LiveKit => "livekit",
                                _ => "bbb-webrtc-sfu",
                            };
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": {
                                    "data": {
                                        "meeting": [{
                                            "meetingId": "mock-meeting-id-30",
                                            "voiceSettings": { "voiceConf": "70001" },
                                            "audioBridge": bridge,
                                            "cameraBridge": bridge,
                                            "screenShareBridge": bridge,
                                            "screenshare": null,
                                            "breakoutRoomsCommonProperties": null
                                        }]
                                    }
                                }
                            }).to_string().into())).await;
                        } else if query.contains("chatSendMessage") {
                            let text = vars.get("chatMessageInMarkdownFormat").and_then(Value::as_str).unwrap_or("").to_string();
                            {
                                let mut s = state.write().await;
                                s.messages.push(json!({
                                    "messageId": Uuid::new_v4().to_string(),
                                    "senderId": user_id,
                                    "senderName": display_name,
                                    "message": text,
                                    "createdAt": Utc::now().to_rfc3339()
                                }));
                                let _ = s.change_tx.send(());
                            }
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "chatSendMessage": true } }
                            }).to_string().into())).await;
                        } else if query.contains("chatSetTyping") {
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "chatSetTyping": true } }
                            }).to_string().into())).await;
                        } else if query.contains("userSetListenOnlyInput") {
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "userSetListenOnlyInput": true } }
                            }).to_string().into())).await;
                        } else if query.contains("userSetSpeechOptions") {
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "userSetSpeechOptions": true } }
                            }).to_string().into())).await;
                        } else if query.contains("userSetConnectionAlive") {
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "userSetConnectionAlive": true } }
                            }).to_string().into())).await;
                        } else if query.contains("chatSetLastSeen") {
                            if let Some(ts) = vars.get("lastSeenAt").and_then(Value::as_str) {
                                state.write().await.chat_last_seen_calls.push(ts.to_string());
                            }
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "chatSetLastSeen": true } }
                            }).to_string().into())).await;
                        } else if query.contains("userSetPresenter") {
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "userSetPresenter": true } }
                            }).to_string().into())).await;
                        } else if query.contains("userSetRaiseHand") {
                            let raised = vars.get("raiseHand").and_then(Value::as_bool).unwrap_or(false);
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "userSetRaiseHand": raised } }
                            }).to_string().into())).await;
                        } else if query.contains("breakoutRoomCreate") {
                            // Strictly enforce official BBB 3.0 (`durationInMinutes`) / 4.0 (`durationInSeconds`) + `inheritLockSettings` + `[BreakoutRoom]!` fields
                            let dur_secs = if cfg.mode == BbbMockServerMode::V4LiveKit {
                                vars.get("durationInSeconds").and_then(Value::as_u64)
                            } else {
                                vars.get("durationInMinutes").and_then(Value::as_u64).map(|m| m * 60)
                            };
                            let has_lock_flag = vars.get("inheritLockSettings").and_then(Value::as_bool).is_some();
                            let rooms_in = vars.get("rooms").and_then(Value::as_array).cloned().unwrap_or_default();
                            let rooms_valid = !rooms_in.is_empty() && rooms_in.iter().all(|r| {
                                r.get("shortName").and_then(Value::as_str).is_some()
                                    && r.get("captureNotesFilename").and_then(Value::as_str).is_some()
                                    && r.get("captureSlidesFilename").and_then(Value::as_str).is_some()
                                    && r.get("allPages").and_then(Value::as_bool).is_some()
                                    && r.get("presId").and_then(Value::as_str).is_some()
                            });
                            if dur_secs.is_none() || !has_lock_flag || !rooms_valid || !query.contains("[BreakoutRoom]!") {
                                let _ = sink.send(Message::Text(json!({
                                    "id": id,
                                    "type": "error",
                                    "payload": [{ "message": "Invalid breakoutRoomCreate schema for BBB 3.0/4.0" }]
                                }).to_string().into())).await;
                                continue;
                            }
                            let dur_secs = dur_secs.unwrap_or(900) as u32;
                            {
                                let mut s = state.write().await;
                                s.breakout_rooms.clear();
                                for (idx, r) in rooms_in.iter().enumerate() {
                                    let seq = (idx + 1) as u32;
                                    let rname = r.get("shortName")
                                        .or_else(|| r.get("name"))
                                        .and_then(Value::as_str)
                                        .unwrap_or("Room")
                                        .to_string();
                                    let free = r.get("freeJoin").and_then(Value::as_bool).unwrap_or(true);
                                    let rid = format!("br-{seq}");
                                    s.breakout_rooms.push(json!({
                                        "breakoutRoomMeetingId": rid,
                                        "shortName": rname,
                                        "sequence": seq,
                                        "durationInSeconds": dur_secs,
                                        "timeRemaining": dur_secs,
                                        "isFreeJoin": free,
                                        "isUserCurrentlyInRoom": false,
                                        "joinURL": Value::Null,
                                        "participants": []
                                    }));
                                }
                                let _ = s.change_tx.send(());
                            }
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "breakoutRoomCreate": true } }
                            }).to_string().into())).await;
                        } else if query.contains("breakoutRoomRequestJoinUrl") {
                            let Some(rid) = vars.get("breakoutRoomMeetingId").and_then(Value::as_str) else {
                                let _ = sink.send(Message::Text(json!({
                                    "id": id,
                                    "type": "error",
                                    "payload": [{ "message": "Missing breakoutRoomMeetingId argument" }]
                                }).to_string().into())).await;
                                continue;
                            };
                            let join_url = format!("{base_url}/html5client/?sessionToken=breakout-{rid}");
                            {
                                let mut s = state.write().await;
                                for r in &mut s.breakout_rooms {
                                    if r.get("breakoutRoomMeetingId").and_then(Value::as_str) == Some(rid) {
                                        r["joinURL"] = json!(join_url);
                                        r["isUserCurrentlyInRoom"] = json!(true);
                                        if let Some(arr) = r.get_mut("participants").and_then(Value::as_array_mut) {
                                            arr.push(json!({
                                                "userId": user_id,
                                                "user": { "name": display_name }
                                            }));
                                        }
                                    }
                                }
                                let _ = s.change_tx.send(());
                            }
                            // Real BBB 3.0/4.0 returns Boolean `true` and delivers `joinURL` on the `breakoutRoom` subscription
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "breakoutRoomRequestJoinUrl": true } }
                            }).to_string().into())).await;
                        } else if query.contains("breakoutRoomSetTime") {
                            let new_secs = if cfg.mode == BbbMockServerMode::V4LiveKit {
                                vars.get("timeInSeconds").and_then(Value::as_u64)
                            } else {
                                vars.get("timeInMinutes").and_then(Value::as_u64).map(|m| m * 60)
                            };
                            let Some(new_secs) = new_secs else {
                                let _ = sink.send(Message::Text(json!({
                                    "id": id,
                                    "type": "error",
                                    "payload": [{ "message": "Invalid breakoutRoomSetTime variable for BBB 3.0/4.0" }]
                                }).to_string().into())).await;
                                continue;
                            };
                            {
                                let mut s = state.write().await;
                                for r in &mut s.breakout_rooms {
                                    r["timeRemaining"] = json!(new_secs);
                                    r["durationInSeconds"] = json!(new_secs);
                                }
                                let _ = s.change_tx.send(());
                            }
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "breakoutRoomSetTime": true } }
                            }).to_string().into())).await;
                        } else if query.contains("breakoutRoomSendMessageToAll") {
                            let msg = vars.get("message").and_then(Value::as_str).unwrap_or("").to_string();
                            state.write().await.broadcasts.push(msg);
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "breakoutRoomSendMessageToAll": true } }
                            }).to_string().into())).await;
                        } else if query.contains("breakoutRoomEndAll") {
                            {
                                let mut s = state.write().await;
                                s.breakout_rooms.clear();
                                let _ = s.change_tx.send(());
                            }
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "breakoutRoomEndAll": true } }
                            }).to_string().into())).await;
                        } else if query.contains("pollCreate") {
                            if vars.get("multipleResponse").and_then(Value::as_bool).is_none()
                                || vars.get("quiz").and_then(Value::as_bool).is_none()
                            {
                                let _ = sink.send(Message::Text(json!({
                                    "id": id,
                                    "type": "error",
                                    "payload": [{ "message": "Invalid pollCreate schema: requires multipleResponse & quiz" }]
                                }).to_string().into())).await;
                                continue;
                            }
                            let pid = vars.get("pollId").and_then(Value::as_str).unwrap_or("poll-1").to_string();
                            let question = vars.get("question").and_then(Value::as_str).unwrap_or("Quick Poll").to_string();
                            let raw_answers: Vec<String> = vars
                                .get("answers")
                                .and_then(Value::as_array)
                                .map(|a| {
                                    a.iter()
                                        .map(|v| v.as_str().unwrap_or("Option").to_string())
                                        .collect()
                                })
                                .unwrap_or_else(|| vec!["Yes".into(), "No".into()]);
                            let options: Vec<Value> = raw_answers
                                .iter()
                                .enumerate()
                                .map(|(i, desc)| {
                                    json!({
                                        "optionId": i as u32,
                                        "optionDesc": desc,
                                    })
                                })
                                .collect();
                            let responses: Vec<Value> = raw_answers
                                .iter()
                                .enumerate()
                                .map(|(i, desc)| {
                                    json!({
                                        "optionId": i as u32,
                                        "optionDesc": desc,
                                        "optionResponsesCount": 0,
                                    })
                                })
                                .collect();
                            {
                                let mut s = state.write().await;
                                s.active_poll = Some(json!({
                                    "pollId": pid,
                                    "questionText": question,
                                    "multipleResponses": false,
                                    "ended": false,
                                    "published": false,
                                    "options": options,
                                    "responses": responses,
                                }));
                                let _ = s.change_tx.send(());
                            }
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "pollCreate": true } }
                            }).to_string().into())).await;
                        } else if query.contains("pollSubmitUserVote") {
                            let answer_ids: Vec<u64> = vars
                                .get("answerIds")
                                .and_then(Value::as_array)
                                .map(|a| a.iter().filter_map(Value::as_u64).collect())
                                .unwrap_or_default();
                            {
                                let mut s = state.write().await;
                                if let Some(ref mut poll) = s.active_poll
                                    && let Some(resps) = poll.get_mut("responses").and_then(Value::as_array_mut)
                                {
                                    for r in resps {
                                        if let Some(oid) = r.get("optionId").and_then(Value::as_u64)
                                            && answer_ids.contains(&oid)
                                        {
                                            let cur = r.get("optionResponsesCount").and_then(Value::as_u64).unwrap_or(0);
                                            r["optionResponsesCount"] = json!(cur + 1);
                                        }
                                    }
                                }
                                let _ = s.change_tx.send(());
                            }
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "pollSubmitUserVote": true } }
                            }).to_string().into())).await;
                        } else if query.contains("pollPublishResult") {
                            {
                                let mut s = state.write().await;
                                if let Some(ref mut poll) = s.active_poll {
                                    poll["published"] = json!(true);
                                    poll["ended"] = json!(true);
                                }
                                let _ = s.change_tx.send(());
                            }
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "pollPublishResult": true } }
                            }).to_string().into())).await;
                        } else if query.contains("pollCancel") {
                            {
                                let mut s = state.write().await;
                                s.active_poll = None;
                                let _ = s.change_tx.send(());
                            }
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "pollCancel": true } }
                            }).to_string().into())).await;
                        } else if query.contains("userLeaveMeeting") {
                            let _ = sink.send(Message::Text(json!({
                                "id": id,
                                "type": "next",
                                "payload": { "data": { "userLeaveMeeting": true } }
                            }).to_string().into())).await;
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    _ => {}
                }
            }
        }
    }
}
