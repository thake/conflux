//! In-process BigBlueButton 3.0+ GraphQL-over-WebSocket (`graphql-transport-ws`) mock server.
//!
//! Supports:
//! - Greenlight room join redirect (`GET /b/{slug}` -> `/html5client/?sessionToken=...`)
//! - `graphql-transport-ws` over `GET /graphql` (`connection_init` -> `connection_ack`)
//! - Waiting room (`WAIT` -> `ALLOW` or `DENY`), participant roster, public chat & typing
//! - Read-only presentation slide + `tldraw` v2 whiteboard annotations
//! - Full interactive **Breakout Rooms** (`breakoutRoomCreate`, `breakoutRoomRequestJoinUrl`,
//!   `breakoutRoomSetTime`, `breakoutRoomSendMessageToAll`, `breakoutRoomEndAll`).

mod breakouts;
mod presentation;
mod sfu_graphql;
use presentation::MockPresentationState;
use sfu_graphql::*;

use axum::Json;
use axum::Router;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::header;
use axum::response::{IntoResponse, Redirect};
use axum::routing::{get, post};
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use jiff::Timestamp;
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
    presentation: MockPresentationState,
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

    pub async fn uploaded_presentations(&self) -> Vec<(String, usize)> {
        self.state
            .read()
            .await
            .presentation
            .uploaded_presentations
            .clone()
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
        presentation: MockPresentationState::default(),
    }));

    let app = Router::new()
        .route("/bigbluebutton/api", get(serve_bbb_api_xml))
        .route("/bigbluebutton/api/stuns", get(serve_bbb_stuns_json))
        .route(
            "/bigbluebutton/presentation/{token}/upload",
            post(presentation::handle_presentation_upload),
        )
        .route("/livekit", axum::routing::head(serve_livekit_head))
        .route("/livekit/", axum::routing::head(serve_livekit_head))
        .route("/b/{slug}", get(greenlight_redirect))
        .route("/rooms/{slug}/join", get(|| async { "Greenlight v3 Room" }))
        .route("/api/v1/rooms/{slug}/join.json", post(greenlight_v3_join))
        .route(
            "/html5client/",
            get(|| async { "BigBlueButton 3.0+ HTML5" }),
        )
        .route("/slides/{num}", get(presentation::serve_numbered_slide_svg))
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

async fn serve_livekit_head(State(state): State<Arc<RwLock<MockRoomState>>>) -> impl IntoResponse {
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
