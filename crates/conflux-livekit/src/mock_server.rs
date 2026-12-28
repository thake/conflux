//! Reusable mock LiveKit RTC server speaking real `livekit-protocol` protobuf over `/rtc`.

use axum::Router;
use axum::extract::ws::{Message as WsMessage, WebSocket};
use axum::extract::{State, WebSocketUpgrade};
use axum::response::IntoResponse;
use axum::routing::get;
use futures_util::{SinkExt, StreamExt};
use livekit_protocol as lk;
use prost::Message as ProstMessage;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::oneshot;

#[derive(Debug, Clone)]
pub struct LiveKitMockConfig {
    pub room_name: String,
    pub server_version: String,
    pub remote_participants: Vec<(String, String)>,
    /// If set, drops the very first WebSocket connection after this delay to test reconnects.
    pub drop_first_connection_after: Option<Duration>,
    /// If set, sends a server-initiated `SignalResponse::Leave(ParticipantRemoved)` after this delay
    /// to verify the client disconnects cleanly without spinning in an infinite reconnect loop.
    pub server_kick_after: Option<Duration>,
    /// Optional TURN relay servers `(url, username, password)` advertised in `JoinResponse::ice_servers`.
    pub turn_servers: Vec<(String, String, String)>,
    /// If set, force-mutes the published audio track and unpublishes the published ScreenShare track
    /// after this delay once a `ScreenShare` track is published.
    pub interrupt_screenshare_and_mute_after: Option<Duration>,
    /// Optional timed sequence of `SubscribedQualityUpdate` frames emitted for the published
    /// camera track once its Publisher SDP Offer is received.
    pub subscribed_quality_script: Vec<(Duration, Vec<(crate::LiveKitVideoQuality, bool)>)>,
    /// Optional Subscriber SDP offer pushed immediately after `JoinResponse` on connection #0.
    pub initial_subscriber_offer_sdp: Option<String>,
    /// When true, rejects `?reconnect=1` resume attempts with HTTP 410 so the client falls back
    /// to a fresh full rejoin (`LiveKitEvent::Reconnected { full_rejoin: true }`).
    pub reject_reconnect_resume: bool,
    /// Optional replacement `other_participants` advertised in `JoinResponse` on reconnect (`conn_num > 0`).
    pub post_rejoin_participants: Option<Vec<(String, String)>>,
    /// When true, sends a WebSocket `Ping` frame before `JoinResponse` on reconnect (`conn_num > 0`).
    pub send_ping_before_rejoin: bool,
    /// When true, sends terminal `SignalResponse::Leave(can_reconnect=false)` + closes WS without
    /// sending `JoinResponse` on reconnect (`conn_num > 0`).
    pub leave_before_rejoin_join: bool,
    /// When true, returns a malformed SDP answer to Publisher Offers on reconnect (`conn_num > 0`)
    /// so `rebuild_publisher_media()` fails deterministically.
    pub fail_publisher_offer_after_rejoin: bool,
}

impl Default for LiveKitMockConfig {
    fn default() -> Self {
        Self {
            room_name: "conflux-livekit-room".into(),
            server_version: "1.13.10-mock".into(),
            remote_participants: vec![("PA_remote_1".into(), "Ada Lovelace".into())],
            drop_first_connection_after: None,
            server_kick_after: None,
            turn_servers: Vec::new(),
            interrupt_screenshare_and_mute_after: None,
            subscribed_quality_script: Vec::new(),
            initial_subscriber_offer_sdp: None,
            reject_reconnect_resume: false,
            post_rejoin_participants: None,
            send_ping_before_rejoin: false,
            leave_before_rejoin_join: false,
            fail_publisher_offer_after_rejoin: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RecordedWsUpgrade {
    pub query: String,
    pub user_agent: Option<String>,
    pub origin: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RecordedAddTrack {
    pub cid: String,
    pub name: String,
    pub kind: i32,
    pub source: i32,
    pub disable_dtx: bool,
    pub audio_features: Vec<i32>,
    pub layer_count: usize,
    pub simulcast_codecs: Vec<String>,
    pub stream: String,
}

#[derive(Debug, Clone)]
pub struct RecordedSubscription {
    pub track_sids: Vec<String>,
    pub subscribe: bool,
}

struct MockShared {
    cfg: LiveKitMockConfig,
    connections: AtomicUsize,
    received_offers: tokio::sync::Mutex<Vec<String>>,
    received_track_settings: tokio::sync::Mutex<Vec<crate::LiveKitTrackSettings>>,
    recorded_upgrades: tokio::sync::Mutex<Vec<RecordedWsUpgrade>>,
    recorded_add_tracks: tokio::sync::Mutex<Vec<RecordedAddTrack>>,
    recorded_subscriptions: tokio::sync::Mutex<Vec<RecordedSubscription>>,
    recorded_metadata_updates: tokio::sync::Mutex<Vec<String>>,
    recorded_answers: tokio::sync::Mutex<Vec<String>>,
}

pub struct LiveKitMockServer {
    pub addr: SocketAddr,
    pub config: LiveKitMockConfig,
    shared: Arc<MockShared>,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl LiveKitMockServer {
    pub fn ws_url(&self) -> String {
        format!("ws://{}/rtc", self.addr)
    }

    pub fn meeting_url(&self, token: &str) -> String {
        format!(
            "http://{}/rooms/{}?token={token}",
            self.addr, self.config.room_name
        )
    }

    pub async fn received_offers(&self) -> Vec<String> {
        self.shared.received_offers.lock().await.clone()
    }

    pub async fn received_track_settings(&self) -> Vec<crate::LiveKitTrackSettings> {
        self.shared.received_track_settings.lock().await.clone()
    }

    pub async fn recorded_upgrades(&self) -> Vec<RecordedWsUpgrade> {
        self.shared.recorded_upgrades.lock().await.clone()
    }

    pub async fn recorded_add_tracks(&self) -> Vec<RecordedAddTrack> {
        self.shared.recorded_add_tracks.lock().await.clone()
    }

    pub async fn recorded_subscriptions(&self) -> Vec<RecordedSubscription> {
        self.shared.recorded_subscriptions.lock().await.clone()
    }

    pub async fn recorded_metadata_updates(&self) -> Vec<String> {
        self.shared.recorded_metadata_updates.lock().await.clone()
    }

    pub async fn recorded_answers(&self) -> Vec<String> {
        self.shared.recorded_answers.lock().await.clone()
    }

    pub fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for LiveKitMockServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

pub async fn start_livekit_mock_server(
    bind: SocketAddr,
    config: LiveKitMockConfig,
) -> std::io::Result<LiveKitMockServer> {
    let shared = Arc::new(MockShared {
        cfg: config.clone(),
        connections: AtomicUsize::new(0),
        received_offers: tokio::sync::Mutex::new(Vec::new()),
        received_track_settings: tokio::sync::Mutex::new(Vec::new()),
        recorded_upgrades: tokio::sync::Mutex::new(Vec::new()),
        recorded_add_tracks: tokio::sync::Mutex::new(Vec::new()),
        recorded_subscriptions: tokio::sync::Mutex::new(Vec::new()),
        recorded_metadata_updates: tokio::sync::Mutex::new(Vec::new()),
        recorded_answers: tokio::sync::Mutex::new(Vec::new()),
    });
    let app = Router::new()
        .route("/rtc", get(livekit_rtc_ws))
        .route("/livekit/rtc", get(livekit_rtc_ws))
        .with_state(Arc::clone(&shared));

    let listener = tokio::net::TcpListener::bind(bind).await?;
    let addr = listener.local_addr()?;
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await;
    });

    Ok(LiveKitMockServer {
        addr,
        config,
        shared,
        shutdown_tx: Some(shutdown_tx),
    })
}

async fn livekit_rtc_ws(
    ws: WebSocketUpgrade,
    uri: axum::http::Uri,
    headers: axum::http::HeaderMap,
    State(shared): State<Arc<MockShared>>,
) -> impl IntoResponse {
    shared
        .recorded_upgrades
        .lock()
        .await
        .push(RecordedWsUpgrade {
            query: uri.query().unwrap_or("").to_string(),
            user_agent: headers
                .get(axum::http::header::USER_AGENT)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string),
            origin: headers
                .get(axum::http::header::ORIGIN)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string),
        });
    if shared.cfg.reject_reconnect_resume && uri.query().is_some_and(|q| q.contains("reconnect=1"))
    {
        return axum::http::StatusCode::GONE.into_response();
    }
    let conn_num = shared.connections.fetch_add(1, Ordering::Relaxed);
    ws.on_upgrade(move |socket| handle_livekit_socket(socket, shared, conn_num))
        .into_response()
}

async fn handle_livekit_socket(socket: WebSocket, shared: Arc<MockShared>, conn_num: usize) {
    let cfg = &shared.cfg;
    let (mut sink, mut stream) = socket.split();

    let active_roster = if conn_num > 0 {
        cfg.post_rejoin_participants
            .as_ref()
            .unwrap_or(&cfg.remote_participants)
    } else {
        &cfg.remote_participants
    };
    let other_participants: Vec<lk::ParticipantInfo> = active_roster
        .iter()
        .map(|(sid, name)| lk::ParticipantInfo {
            sid: sid.clone(),
            identity: sid.clone(),
            name: name.clone(),
            state: lk::participant_info::State::Active as i32,
            ..Default::default()
        })
        .collect();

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
                sid: "RM_mock_livekit".into(),
                name: cfg.room_name.clone(),
                ..Default::default()
            }),
            participant: Some(lk::ParticipantInfo {
                sid: "PA_local_conflux".into(),
                identity: "conflux-local".into(),
                name: "Conflux User".into(),
                state: lk::participant_info::State::Active as i32,
                ..Default::default()
            }),
            other_participants,
            ice_servers,
            server_version: cfg.server_version.clone(),
            ping_interval: 15,
            ping_timeout: 30,
            subscriber_primary: true,
            ..Default::default()
        })),
    };
    if conn_num > 0 && cfg.leave_before_rejoin_join {
        let leave = lk::SignalResponse {
            message: Some(lk::signal_response::Message::Leave(lk::LeaveRequest {
                can_reconnect: false,
                reason: lk::DisconnectReason::ParticipantRemoved as i32,
                action: lk::leave_request::Action::Disconnect as i32,
                regions: None,
            })),
        };
        let _ = sink
            .send(WsMessage::Binary(leave.encode_to_vec().into()))
            .await;
        let _ = sink.close().await;
        return;
    }

    if conn_num > 0 && cfg.send_ping_before_rejoin {
        let _ = sink.send(WsMessage::Ping(vec![1, 2, 3].into())).await;
    }

    let _ = sink
        .send(WsMessage::Binary(join_resp.encode_to_vec().into()))
        .await;

    if conn_num == 0
        && let Some(ref sdp) = cfg.initial_subscriber_offer_sdp
    {
        let offer_resp = lk::SignalResponse {
            message: Some(lk::signal_response::Message::Offer(
                lk::SessionDescription {
                    r#type: "offer".into(),
                    sdp: sdp.clone(),
                    id: 1,
                    mid_to_track_id: Default::default(),
                },
            )),
        };
        let _ = sink
            .send(WsMessage::Binary(offer_resp.encode_to_vec().into()))
            .await;
    }

    let drop_sleep = if conn_num == 0 {
        cfg.drop_first_connection_after
            .map(|d| Box::pin(tokio::time::sleep(d)))
    } else {
        None
    };
    let mut drop_sleep = drop_sleep;

    let kick_sleep = cfg
        .server_kick_after
        .map(|d| Box::pin(tokio::time::sleep(d)));
    let mut kick_sleep = kick_sleep;

    let mut track_seq = 0u32;
    let mut audio_sid: Option<String> = None;
    let mut cam_sid: Option<String> = None;
    let mut pending_ss_sid: Option<String> = None;
    loop {
        let next_msg = tokio::select! {
            msg = stream.next() => msg,
            _ = async {
                if let Some(ref mut s) = drop_sleep {
                    s.as_mut().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                let _ = sink.close().await;
                return;
            }
            _ = async {
                if let Some(ref mut s) = kick_sleep {
                    s.as_mut().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                let leave = lk::SignalResponse {
                    message: Some(lk::signal_response::Message::Leave(lk::LeaveRequest {
                        can_reconnect: false,
                        reason: lk::DisconnectReason::ParticipantRemoved as i32,
                        action: lk::leave_request::Action::Disconnect as i32,
                        regions: None,
                    })),
                };
                let _ = sink
                    .send(WsMessage::Binary(leave.encode_to_vec().into()))
                    .await;
                let _ = sink.close().await;
                return;
            }
        };
        let Some(Ok(msg)) = next_msg else {
            break;
        };
        let WsMessage::Binary(bin) = msg else {
            continue;
        };
        let Ok(req) = lk::SignalRequest::decode(bin.as_ref()) else {
            continue;
        };
        let Some(inner) = req.message else {
            continue;
        };
        match inner {
            lk::signal_request::Message::PingReq(p) => {
                let resp = lk::SignalResponse {
                    message: Some(lk::signal_response::Message::PongResp(lk::Pong {
                        last_ping_timestamp: p.timestamp,
                        timestamp: p.timestamp,
                    })),
                };
                let _ = sink
                    .send(WsMessage::Binary(resp.encode_to_vec().into()))
                    .await;
            }
            lk::signal_request::Message::AddTrack(add) => {
                #[allow(deprecated)]
                shared
                    .recorded_add_tracks
                    .lock()
                    .await
                    .push(RecordedAddTrack {
                        cid: add.cid.clone(),
                        name: add.name.clone(),
                        kind: add.r#type,
                        source: add.source,
                        disable_dtx: add.disable_dtx,
                        audio_features: add.audio_features.clone(),
                        layer_count: add.layers.len(),
                        simulcast_codecs: add
                            .simulcast_codecs
                            .iter()
                            .map(|c| c.codec.clone())
                            .collect(),
                        stream: add.stream.clone(),
                    });
                track_seq += 1;
                let sid = format!("TR_mock_{track_seq}");
                if add.source == lk::TrackSource::Microphone as i32 {
                    audio_sid = Some(sid.clone());
                } else if add.source == lk::TrackSource::Camera as i32 {
                    cam_sid = Some(sid.clone());
                } else if add.source == lk::TrackSource::ScreenShare as i32 {
                    pending_ss_sid = Some(sid.clone());
                }
                let resp = lk::SignalResponse {
                    message: Some(lk::signal_response::Message::TrackPublished(
                        lk::TrackPublishedResponse {
                            cid: add.cid,
                            track: Some(lk::TrackInfo {
                                sid,
                                name: add.name,
                                r#type: add.r#type,
                                source: add.source,
                                muted: add.muted,
                                width: add.width,
                                height: add.height,
                                ..Default::default()
                            }),
                        },
                    )),
                };
                let _ = sink
                    .send(WsMessage::Binary(resp.encode_to_vec().into()))
                    .await;
            }
            lk::signal_request::Message::UpdateMetadata(upd) => {
                shared
                    .recorded_metadata_updates
                    .lock()
                    .await
                    .push(upd.name.clone());
            }
            lk::signal_request::Message::Offer(offer) => {
                shared.received_offers.lock().await.push(offer.sdp.clone());
                let answer_sdp = if conn_num > 0 && cfg.fail_publisher_offer_after_rejoin {
                    "v=0\r\ninvalid".to_string()
                } else {
                    build_mock_sdp_answer(&offer.sdp)
                };
                let resp = lk::SignalResponse {
                    message: Some(lk::signal_response::Message::Answer(
                        lk::SessionDescription {
                            r#type: "answer".into(),
                            sdp: answer_sdp,
                            id: offer.id,
                            mid_to_track_id: Default::default(),
                        },
                    )),
                };
                let _ = sink
                    .send(WsMessage::Binary(resp.encode_to_vec().into()))
                    .await;
                if let Some(ref csid) = cam_sid
                    && !cfg.subscribed_quality_script.is_empty()
                {
                    for (delay, qualities) in &cfg.subscribed_quality_script {
                        tokio::time::sleep(*delay).await;
                        let upd = lk::SignalResponse {
                            message: Some(lk::signal_response::Message::SubscribedQualityUpdate(
                                lk::SubscribedQualityUpdate {
                                    track_sid: csid.clone(),
                                    subscribed_codecs: vec![lk::SubscribedCodec {
                                        codec: "video/vp8".into(),
                                        qualities: qualities
                                            .iter()
                                            .map(|(q, en)| lk::SubscribedQuality {
                                                quality: q.to_proto(),
                                                enabled: *en,
                                            })
                                            .collect(),
                                    }],
                                    ..Default::default()
                                },
                            )),
                        };
                        let _ = sink
                            .send(WsMessage::Binary(upd.encode_to_vec().into()))
                            .await;
                    }
                }
                if let Some(ss_sid) = pending_ss_sid.take()
                    && let Some(delay) = cfg.interrupt_screenshare_and_mute_after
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
                            .send(WsMessage::Binary(mute_resp.encode_to_vec().into()))
                            .await;
                    }
                    let unpub_resp = lk::SignalResponse {
                        message: Some(lk::signal_response::Message::TrackUnpublished(
                            lk::TrackUnpublishedResponse { track_sid: ss_sid },
                        )),
                    };
                    let _ = sink
                        .send(WsMessage::Binary(unpub_resp.encode_to_vec().into()))
                        .await;
                }
            }
            lk::signal_request::Message::TrackSetting(ts) => {
                shared
                    .received_track_settings
                    .lock()
                    .await
                    .push(crate::LiveKitTrackSettings {
                        track_sids: ts.track_sids,
                        disabled: ts.disabled,
                        width: ts.width,
                        height: ts.height,
                        quality: crate::LiveKitVideoQuality::from_proto(ts.quality),
                        fps: ts.fps,
                        priority: ts.priority,
                    });
            }
            lk::signal_request::Message::Subscription(sub) => {
                shared
                    .recorded_subscriptions
                    .lock()
                    .await
                    .push(RecordedSubscription {
                        track_sids: sub.track_sids,
                        subscribe: sub.subscribe,
                    });
            }
            lk::signal_request::Message::Answer(ans) => {
                shared.recorded_answers.lock().await.push(ans.sdp);
            }
            lk::signal_request::Message::Leave(_) => break,
            _ => {}
        }
    }
}

fn build_mock_sdp_answer(offer_sdp: &str) -> String {
    let mut mids: Vec<(String, String, String, Vec<String>)> = Vec::new();
    let mut cur_kind: Option<String> = None;
    let mut cur_mid: Option<String> = None;
    let mut cur_pt: Option<String> = None;
    let mut cur_codec_lines: Vec<String> = Vec::new();

    for line in offer_sdp.lines() {
        let l = line.trim();
        if let Some(rest) = l.strip_prefix("m=") {
            if let (Some(k), Some(m)) = (cur_kind.take(), cur_mid.take()) {
                mids.push((
                    k,
                    m,
                    cur_pt.take().unwrap_or_else(|| "111".into()),
                    std::mem::take(&mut cur_codec_lines),
                ));
            }
            let parts: Vec<&str> = rest.split_whitespace().collect();
            cur_kind = parts.first().map(|s| (*s).to_string());
            cur_pt = parts.get(3).map(|s| (*s).to_string());
            cur_codec_lines.clear();
        } else if let Some(mid) = l.strip_prefix("a=mid:") {
            cur_mid = Some(mid.to_string());
        } else if l.starts_with("a=extmap:") {
            cur_codec_lines.push(l.to_string());
        } else if let Some(rid_rest) = l.strip_prefix("a=rid:") {
            if let Some(id) = rid_rest.strip_suffix(" send") {
                cur_codec_lines.push(format!("a=rid:{id} recv"));
            }
        } else if let Some(sim_rest) = l.strip_prefix("a=simulcast:send ") {
            cur_codec_lines.push(format!("a=simulcast:recv {sim_rest}"));
        } else if let Some(ref pt) = cur_pt {
            let rtpmap_prefix = format!("a=rtpmap:{pt} ");
            let fmtp_prefix = format!("a=fmtp:{pt} ");
            if l.starts_with(&rtpmap_prefix) || l.starts_with(&fmtp_prefix) {
                cur_codec_lines.push(l.to_string());
            }
        }
    }
    if let (Some(k), Some(m)) = (cur_kind, cur_mid) {
        mids.push((
            k,
            m,
            cur_pt.unwrap_or_else(|| "111".into()),
            cur_codec_lines,
        ));
    }
    if mids.is_empty() {
        mids.push((
            "audio".into(),
            "0".into(),
            "111".into(),
            vec!["a=rtpmap:111 opus/48000/2".into()],
        ));
    }

    let bundle_ids: Vec<&str> = mids.iter().map(|(_, m, _, _)| m.as_str()).collect();
    let mut sdp = format!(
        "v=0\r\n\
         o=livekit-mock 1 2 IN IP4 127.0.0.1\r\n\
         s=-\r\n\
         t=0 0\r\n\
         a=group:BUNDLE {}\r\n\
         a=msid-semantic: WMS\r\n",
        bundle_ids.join(" ")
    );
    for (kind, mid, pt, codec_lines) in mids {
        if kind == "application" {
            sdp.push_str(&format!(
                "m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n\
                 c=IN IP4 127.0.0.1\r\n\
                 a=mid:{mid}\r\n\
                 a=ice-ufrag:mockufrag\r\n\
                 a=ice-pwd:mockpassword123456789012\r\n\
                 a=fingerprint:sha-256 00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF\r\n\
                 a=setup:active\r\n\
                 a=sctp-port:5000\r\n"
            ));
            continue;
        }
        let rtpmap = if !codec_lines.is_empty() {
            let mut joined = codec_lines.join("\r\n");
            joined.push_str("\r\n");
            joined
        } else if kind == "audio" {
            format!("a=rtpmap:{pt} opus/48000/2\r\n")
        } else {
            format!("a=rtpmap:{pt} VP8/90000\r\n")
        };
        sdp.push_str(&format!(
            "m={kind} 9 UDP/TLS/RTP/SAVPF {pt}\r\n\
             c=IN IP4 127.0.0.1\r\n\
             a=mid:{mid}\r\n\
             a=ice-ufrag:mockufrag\r\n\
             a=ice-pwd:mockpassword123456789012\r\n\
             a=fingerprint:sha-256 00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF\r\n\
             a=setup:active\r\n\
             a=recvonly\r\n\
             a=rtcp-mux\r\n\
             {rtpmap}"
        ));
    }
    sdp
}
