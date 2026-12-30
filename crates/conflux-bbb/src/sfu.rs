//! BigBlueButton 3.0+ `bbb-webrtc-sfu` WebSocket media signaling client (`/bbb-webrtc-sfu`).
//!
//! Pure-Rust signaling layer that negotiates standard WebRTC SDP Offer/Answer and Trickle ICE
//! with `bbb-webrtc-sfu` (backed by mediasoup or LiveKit) for:
//! - Full-duplex Opus audio (`type: "audio"`)
//! - Outbound webcam & inbound multi-participant webcams (`type: "video"`)
//! - Outbound & inbound screen sharing (`type: "screenshare"`)

use crate::error::{BbbError, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use tokio::sync::{Mutex, broadcast, mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tracing::{debug, info, warn};

static AUDIO_SESSION_COUNTER: AtomicU32 = AtomicU32::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SfuMediaType {
    Audio,
    Video,
    Screenshare,
}

impl SfuMediaType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Audio => "audio",
            Self::Video => "video",
            Self::Screenshare => "screenshare",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SfuRole {
    SendRecv,
    PassiveSendRecv,
    Share,
    Viewer,
    Send,
    Recv,
}

impl SfuRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SendRecv => "sendrecv",
            Self::PassiveSendRecv => "passive-sendrecv",
            Self::Share => "share",
            Self::Viewer => "viewer",
            Self::Send => "send",
            Self::Recv => "recv",
        }
    }
}

#[derive(Debug, Clone)]
pub enum SfuEvent {
    IceCandidate {
        media_type: String,
        camera_id: Option<String>,
        candidate: String,
    },
    PlayStart {
        media_type: String,
        camera_id: Option<String>,
    },
    PlayStop {
        media_type: String,
        camera_id: Option<String>,
    },
    MediaFlowing {
        media_type: String,
    },
    StopSharing {
        media_type: String,
    },
    Disconnected {
        reason: String,
    },
    Error {
        camera_id: Option<String>,
        code: i64,
        reason: String,
    },
}

struct PendingStartEntry {
    media_type: &'static str,
    camera_id: Option<String>,
    tx: oneshot::Sender<Result<String>>,
}

impl PendingStartEntry {
    fn matches(&self, msg_type: Option<&str>, msg_camera_id: Option<&str>) -> bool {
        if let Some(t) = msg_type
            && !t.is_empty()
            && t != self.media_type
        {
            return false;
        }
        if let (Some(expected_cid), Some(actual_cid)) = (self.camera_id.as_deref(), msg_camera_id)
            && !actual_cid.is_empty()
            && expected_cid != actual_cid
        {
            return false;
        }
        true
    }
}

type PendingStart = Arc<Mutex<Option<PendingStartEntry>>>;

#[derive(Debug, Clone)]
pub struct SfuScreenshareParams<'a> {
    pub internal_meeting_id: &'a str,
    pub voice_bridge: &'a str,
    pub user_name: &'a str,
    pub caller_name: &'a str,
    pub has_audio: bool,
    pub content_type: &'a str,
    pub bitrate: u32,
    pub width: u32,
    pub height: u32,
}

enum SfuWsOutgoing {
    Text(String),
    TextAndFlush(String, oneshot::Sender<()>),
}

/// Live WebSocket signaling client to BigBlueButton's `/bbb-webrtc-sfu` endpoint.
pub struct BbbSfuClient {
    ws_tx: mpsc::Sender<SfuWsOutgoing>,
    start_lock: Arc<Mutex<()>>,
    pending_start: PendingStart,
    events_tx: broadcast::Sender<SfuEvent>,
    closed_intentionally: Arc<AtomicBool>,
    disconnected: Arc<AtomicBool>,
    task: tokio::task::JoinHandle<()>,
}

impl BbbSfuClient {
    pub async fn connect(ws_sfu_url: &str, session_token: &str) -> Result<Self> {
        Self::connect_with_cookie(ws_sfu_url, session_token, None).await
    }

    pub async fn connect_with_cookie(
        ws_sfu_url: &str,
        session_token: &str,
        cookie: Option<&str>,
    ) -> Result<Self> {
        let mut full_url = ws_sfu_url.to_string();
        if !full_url.contains("sessionToken=") {
            if full_url.contains('?') {
                full_url.push_str(&format!("&sessionToken={session_token}"));
            } else {
                full_url.push_str(&format!("?sessionToken={session_token}"));
            }
        }
        let mut req = full_url.as_str().into_client_request().map_err(|_| {
            BbbError::WebSocket(format!(
                "Invalid SFU WS URL: {}",
                crate::url::redact_untrusted_url(&full_url)
            ))
        })?;
        req.headers_mut().insert(
            "User-Agent",
            HeaderValue::from_static(crate::client::BBB_BROWSER_USER_AGENT),
        );
        req.headers_mut().insert(
            "Accept-Language",
            HeaderValue::from_static(crate::client::BBB_ACCEPT_LANGUAGE),
        );
        req.headers_mut()
            .insert("Cache-Control", HeaderValue::from_static("no-cache"));
        req.headers_mut()
            .insert("Pragma", HeaderValue::from_static("no-cache"));
        if let Some(origin) = conflux_common::derive_http_origin(&full_url)
            && let Ok(orig_hv) = HeaderValue::from_str(&origin)
        {
            req.headers_mut().insert("Origin", orig_hv);
        }
        req.headers_mut().insert(
            "X-Session-Token",
            HeaderValue::from_str(session_token)
                .map_err(|e| BbbError::WebSocket(format!("Invalid SFU token header: {e}")))?,
        );
        if let Some(c) = cookie
            && !c.is_empty()
            && let Ok(hv) = HeaderValue::from_str(c)
        {
            req.headers_mut().insert("Cookie", hv);
        }

        let mut ws_cfg = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default();
        ws_cfg.max_message_size = Some(4 * 1024 * 1024);
        ws_cfg.max_frame_size = Some(1024 * 1024);
        let (ws_stream, _) = conflux_common::proxy::connect_ws_with_proxy(
            req,
            Some(ws_cfg),
            conflux_common::proxy::DEFAULT_CONNECT_TIMEOUT,
        )
        .await
        .map_err(|e| {
            BbbError::WebSocket(format!(
                "bbb-webrtc-sfu connect failed: {}",
                crate::url::redact_untrusted_url(&e.to_string())
            ))
        })?;
        let (mut ws_sink, mut ws_source) = ws_stream.split();

        let (ws_tx, mut ws_rx) = mpsc::channel::<SfuWsOutgoing>(64);
        let pending_start: PendingStart = Arc::new(Mutex::new(None));
        let pending_bg = Arc::clone(&pending_start);
        let (events_tx, _) = broadcast::channel(128);
        let events_bg = events_tx.clone();
        let closed_intentionally = Arc::new(AtomicBool::new(false));
        let closed_bg = Arc::clone(&closed_intentionally);
        let disconnected = Arc::new(AtomicBool::new(false));
        let disconnected_bg = Arc::clone(&disconnected);

        let redacted_sfu_url = ws_sfu_url.split('?').next().unwrap_or(ws_sfu_url);
        info!(
            url = redacted_sfu_url,
            "Connected to bbb-webrtc-sfu WebSocket"
        );

        let task = tokio::spawn(async move {
            let mut ping_interval = tokio::time::interval(std::time::Duration::from_secs(15));
            let disconnect_reason: String = loop {
                tokio::select! {
                    _ = ping_interval.tick() => {
                        if ws_sink.send(Message::Text(json!({ "id": "ping" }).to_string().into())).await.is_err() {
                            break "SFU ping send failed".into();
                        }
                    }
                    Some(out) = ws_rx.recv() => {
                        match out {
                            SfuWsOutgoing::Text(text) => {
                                if ws_sink.send(Message::Text(text.into())).await.is_err() {
                                    break "SFU WebSocket send failed".into();
                                }
                            }
                            SfuWsOutgoing::TextAndFlush(text, ack) => {
                                let res = ws_sink.send(Message::Text(text.into())).await;
                                let _ = ws_sink.flush().await;
                                let _ = ack.send(());
                                if res.is_err() {
                                    break "SFU WebSocket send failed".into();
                                }
                            }
                        }
                    }
                    incoming = ws_source.next() => {
                        match incoming {
                            Some(Ok(Message::Text(txt))) => {
                                if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                                    let id = v.get("id").and_then(Value::as_str).unwrap_or("");
                                    match id {
                                        "startResponse" => {
                                            let ans = v.get("sdpAnswer")
                                                .and_then(Value::as_str)
                                                .map(str::to_string);
                                            let msg_type = v.get("type").and_then(Value::as_str);
                                            let msg_cid = v.get("cameraId").and_then(Value::as_str);
                                            let matched = {
                                                let mut guard = pending_bg.lock().await;
                                                if guard.as_ref().is_some_and(|p| p.matches(msg_type, msg_cid)) {
                                                    guard.take()
                                                } else {
                                                    None
                                                }
                                            };
                                            if let Some(entry) = matched {
                                                match ans {
                                                    Some(sdp) => { let _ = entry.tx.send(Ok(sdp)); }
                                                    None => {
                                                        let _ = entry.tx.send(Err(BbbError::WebSocket(
                                                            "bbb-webrtc-sfu startResponse missing sdpAnswer".into()
                                                        )));
                                                    }
                                                }
                                            }
                                        }
                                        "iceCandidate" => {
                                            if let Some(cand) = v.pointer("/candidate/candidate")
                                                .or_else(|| v.get("candidate"))
                                                .and_then(Value::as_str)
                                            {
                                                let _ = events_bg.send(SfuEvent::IceCandidate {
                                                    media_type: v.get("type").and_then(Value::as_str).unwrap_or("").to_string(),
                                                    camera_id: v.get("cameraId").and_then(Value::as_str).map(str::to_string),
                                                    candidate: cand.to_string(),
                                                });
                                            }
                                        }
                                        "playStart" => {
                                            let media_type = v.get("type").and_then(Value::as_str).unwrap_or("").to_string();
                                            let camera_id = v.get("cameraId").and_then(Value::as_str).map(str::to_string);
                                            info!(%media_type, ?camera_id, "bbb-webrtc-sfu playStart received");
                                            let _ = events_bg.send(SfuEvent::PlayStart {
                                                media_type,
                                                camera_id,
                                            });
                                        }
                                        "playStop" => {
                                            let media_type = v.get("type").and_then(Value::as_str).unwrap_or("").to_string();
                                            let camera_id = v.get("cameraId").and_then(Value::as_str).map(str::to_string);
                                            warn!(%media_type, ?camera_id, "bbb-webrtc-sfu playStop received");
                                            let _ = events_bg.send(SfuEvent::PlayStop {
                                                media_type,
                                                camera_id,
                                            });
                                        }
                                        "webRTCAudioSuccess" => {
                                            let _ = events_bg.send(SfuEvent::MediaFlowing {
                                                media_type: v.get("type").and_then(Value::as_str).unwrap_or("audio").to_string(),
                                            });
                                        }
                                        "stopSharing" => {
                                            let _ = events_bg.send(SfuEvent::StopSharing {
                                                media_type: v.get("type").and_then(Value::as_str).unwrap_or("screenshare").to_string(),
                                            });
                                        }
                                        "error" => {
                                            let code = v.get("code").and_then(Value::as_i64).unwrap_or(-1);
                                            let reason = v.get("reason").and_then(Value::as_str).unwrap_or("unknown").to_string();
                                            let msg_type = v.get("type").and_then(Value::as_str);
                                            let msg_cid = v.get("cameraId").and_then(Value::as_str);
                                            warn!(code, %reason, raw = %txt, "bbb-webrtc-sfu error message");
                                            let matched = {
                                                let mut guard = pending_bg.lock().await;
                                                if guard.as_ref().is_some_and(|p| p.matches(msg_type, msg_cid)) {
                                                    guard.take()
                                                } else {
                                                    None
                                                }
                                            };
                                            if let Some(entry) = matched {
                                                let _ = entry.tx.send(Err(BbbError::WebSocket(format!("SFU error {code}: {reason}"))));
                                            }
                                            let _ = events_bg.send(SfuEvent::Error {
                                                camera_id: msg_cid.map(str::to_string),
                                                code,
                                                reason,
                                            });
                                        }
                                        "pong" => { debug!("bbb-webrtc-sfu pong"); }
                                        other => { debug!(id = other, raw = %txt, "bbb-webrtc-sfu unhandled message"); }
                                    }
                                }
                            }
                            Some(Ok(Message::Close(_))) | None => {
                                break "SFU WebSocket closed".into();
                            }
                            Some(Err(e)) => {
                                warn!(error = %e, "bbb-webrtc-sfu WS read error");
                                break format!("SFU WebSocket error: {e}");
                            }
                            _ => {}
                        }
                    }
                }
            };
            disconnected_bg.store(true, Ordering::Relaxed);
            if !closed_bg.load(Ordering::Relaxed) {
                if let Some(entry) = pending_bg.lock().await.take() {
                    let _ = entry
                        .tx
                        .send(Err(BbbError::WebSocket(disconnect_reason.clone())));
                }
                let _ = events_bg.send(SfuEvent::Disconnected {
                    reason: disconnect_reason,
                });
            }
        });

        Ok(Self {
            ws_tx,
            start_lock: Arc::new(Mutex::new(())),
            pending_start,
            events_tx,
            closed_intentionally,
            disconnected,
            task,
        })
    }

    pub fn is_closed(&self) -> bool {
        self.closed_intentionally.load(Ordering::Relaxed)
            || self.disconnected.load(Ordering::Relaxed)
            || self.task.is_finished()
    }

    async fn send_text(&self, payload: String) -> Result<()> {
        self.ws_tx
            .send(SfuWsOutgoing::Text(payload))
            .await
            .map_err(|_| BbbError::NotConnected)
    }

    async fn send_text_flushed(&self, payload: String) -> Result<()> {
        let (ack_tx, ack_rx) = oneshot::channel();
        self.ws_tx
            .send(SfuWsOutgoing::TextAndFlush(payload, ack_tx))
            .await
            .map_err(|_| BbbError::NotConnected)?;
        let _ = tokio::time::timeout(std::time::Duration::from_millis(500), ack_rx).await;
        Ok(())
    }

    pub fn subscribe(&self) -> broadcast::Receiver<SfuEvent> {
        self.events_tx.subscribe()
    }

    /// Sends a `bbb-webrtc-sfu` `start` request with a WebRTC SDP offer and awaits `sdpAnswer`.
    pub async fn start_media(
        &self,
        media_type: SfuMediaType,
        role: SfuRole,
        camera_id: Option<&str>,
        sdp_offer: &str,
    ) -> Result<String> {
        let _guard = self.start_lock.lock().await;
        let (tx, rx) = oneshot::channel();
        *self.pending_start.lock().await = Some(PendingStartEntry {
            media_type: media_type.as_str(),
            camera_id: camera_id.map(str::to_string),
            tx,
        });

        let mut payload = json!({
            "id": "start",
            "type": media_type.as_str(),
            "role": role.as_str(),
            "sdpOffer": sdp_offer,
        });
        if media_type == SfuMediaType::Video && role == SfuRole::Share {
            payload["bitrate"] = json!(300);
            payload["record"] = json!(false);
        }
        if let Some(cid) = camera_id {
            payload["cameraId"] = json!(cid);
        }

        self.send_text(payload.to_string()).await?;

        tokio::time::timeout(std::time::Duration::from_secs(10), rx)
            .await
            .map_err(|_| BbbError::WebSocket("bbb-webrtc-sfu startResponse timed out".into()))?
            .map_err(|_| BbbError::WebSocket("bbb-webrtc-sfu channel closed".into()))?
    }

    /// Starts server-offered BBB 3.0 `fullaudio` (`role: "sendrecv"` or `"passive-sendrecv"`)
    /// and returns mediasoup's SDP Offer (delivered in `startResponse.sdpAnswer`).
    pub async fn start_audio_server_offered(
        &self,
        role: SfuRole,
        transparent_listen_only: bool,
    ) -> Result<String> {
        let _guard = self.start_lock.lock().await;
        let (tx, rx) = oneshot::channel();
        *self.pending_start.lock().await = Some(PendingStartEntry {
            media_type: "audio",
            camera_id: None,
            tx,
        });

        let session_num = AUDIO_SESSION_COUNTER.fetch_add(1, Ordering::Relaxed);
        let payload = json!({
            "id": "start",
            "type": "audio",
            "role": role.as_str(),
            "clientSessionNumber": session_num,
            "extension": Value::Null,
            "transparentListenOnly": transparent_listen_only,
        });

        self.send_text(payload.to_string()).await?;

        tokio::time::timeout(std::time::Duration::from_secs(10), rx)
            .await
            .map_err(|_| {
                BbbError::WebSocket("bbb-webrtc-sfu audio startResponse timed out".into())
            })?
            .map_err(|_| BbbError::WebSocket("bbb-webrtc-sfu channel closed".into()))?
    }

    /// Sends the client SDP Answer back to `bbb-webrtc-sfu` for server-offered audio.
    /// Note: BBB 3.0 audio `subscriberAnswer` uses key `"sdpOffer"` (unlike video's `"answer"`).
    pub async fn send_audio_subscriber_answer(
        &self,
        role: SfuRole,
        sdp_answer: &str,
    ) -> Result<()> {
        let payload = json!({
            "id": "subscriberAnswer",
            "type": "audio",
            "role": role.as_str(),
            "sdpOffer": sdp_answer,
        });
        self.send_text_flushed(payload.to_string()).await?;
        // Give bbb-webrtc-sfu a brief moment to invoke mediasoup transport.connect()
        // before our WebRTC peer transmits DTLS ClientHello (prevents DtlsTransport::Reset).
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        Ok(())
    }

    /// Starts a server-offered BBB 3.0 remote webcam subscription (`role: "viewer"`, `sdpOffer: null`)
    /// and returns mediasoup's SDP Offer.
    pub async fn start_video_viewer(&self, camera_id: &str) -> Result<String> {
        let _guard = self.start_lock.lock().await;
        let (tx, rx) = oneshot::channel();
        *self.pending_start.lock().await = Some(PendingStartEntry {
            media_type: "video",
            camera_id: Some(camera_id.to_string()),
            tx,
        });

        let payload = json!({
            "id": "start",
            "type": "video",
            "role": "viewer",
            "cameraId": camera_id,
            "sdpOffer": Value::Null,
            "bitrate": 300,
            "record": false,
        });

        self.send_text(payload.to_string()).await?;

        tokio::time::timeout(std::time::Duration::from_secs(10), rx)
            .await
            .map_err(|_| {
                BbbError::WebSocket("bbb-webrtc-sfu video viewer startResponse timed out".into())
            })?
            .map_err(|_| BbbError::WebSocket("bbb-webrtc-sfu channel closed".into()))?
    }

    /// Sends the client SDP Answer back to `bbb-webrtc-sfu` for a server-offered video viewer stream.
    pub async fn send_video_subscriber_answer(
        &self,
        camera_id: &str,
        sdp_answer: &str,
    ) -> Result<()> {
        let payload = json!({
            "id": "subscriberAnswer",
            "type": "video",
            "role": "viewer",
            "cameraId": camera_id,
            "answer": sdp_answer,
        });
        self.send_text_flushed(payload.to_string()).await?;
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        Ok(())
    }

    /// Starts an outbound BBB 3.0 `bbb-webrtc-sfu` screenshare (`role: "send"`, client-offered)
    /// using the exact `ScreenshareBroker.sendStartReq` JSON schema from `bigbluebutton` `v3.0.x-release`.
    pub async fn start_screenshare_sender(
        &self,
        params: &SfuScreenshareParams<'_>,
        sdp_offer: &str,
    ) -> Result<String> {
        let _guard = self.start_lock.lock().await;
        let (tx, rx) = oneshot::channel();
        *self.pending_start.lock().await = Some(PendingStartEntry {
            media_type: "screenshare",
            camera_id: None,
            tx,
        });

        let payload = json!({
            "id": "start",
            "type": "screenshare",
            "role": "send",
            "internalMeetingId": params.internal_meeting_id,
            "voiceBridge": params.voice_bridge,
            "userName": params.user_name,
            "callerName": params.caller_name,
            "sdpOffer": sdp_offer,
            "hasAudio": params.has_audio,
            "contentType": params.content_type,
            "bitrate": params.bitrate,
            "vw": params.width,
            "vh": params.height,
        });

        self.send_text(payload.to_string()).await?;

        tokio::time::timeout(std::time::Duration::from_secs(10), rx)
            .await
            .map_err(|_| {
                BbbError::WebSocket(
                    "bbb-webrtc-sfu screenshare send startResponse timed out".into(),
                )
            })?
            .map_err(|_| BbbError::WebSocket("bbb-webrtc-sfu channel closed".into()))?
    }

    /// Starts an inbound BBB 3.0 `bbb-webrtc-sfu` screenshare subscription (`role: "recv"`,
    /// server-offered — `sdpOffer` omitted) and returns mediasoup's SDP Offer.
    pub async fn start_screenshare_viewer(
        &self,
        params: &SfuScreenshareParams<'_>,
    ) -> Result<String> {
        let _guard = self.start_lock.lock().await;
        let (tx, rx) = oneshot::channel();
        *self.pending_start.lock().await = Some(PendingStartEntry {
            media_type: "screenshare",
            camera_id: None,
            tx,
        });

        let payload = json!({
            "id": "start",
            "type": "screenshare",
            "role": "recv",
            "internalMeetingId": params.internal_meeting_id,
            "voiceBridge": params.voice_bridge,
            "userName": params.user_name,
            "callerName": params.caller_name,
            "hasAudio": params.has_audio,
            "contentType": params.content_type,
            "bitrate": params.bitrate,
        });

        self.send_text(payload.to_string()).await?;

        tokio::time::timeout(std::time::Duration::from_secs(10), rx)
            .await
            .map_err(|_| {
                BbbError::WebSocket(
                    "bbb-webrtc-sfu screenshare viewer startResponse timed out".into(),
                )
            })?
            .map_err(|_| BbbError::WebSocket("bbb-webrtc-sfu channel closed".into()))?
    }

    /// Sends the client SDP Answer back to `bbb-webrtc-sfu` for a server-offered screenshare viewer.
    /// Matches `ScreenshareBroker.sendLocalDescription` (`id: "subscriberAnswer"`, key `"answer"`).
    pub async fn send_screenshare_subscriber_answer(
        &self,
        voice_bridge: &str,
        caller_name: &str,
        sdp_answer: &str,
    ) -> Result<()> {
        let payload = json!({
            "id": "subscriberAnswer",
            "type": "screenshare",
            "role": "recv",
            "voiceBridge": voice_bridge,
            "callerName": caller_name,
            "answer": sdp_answer,
        });
        self.send_text_flushed(payload.to_string()).await?;
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        Ok(())
    }

    /// Sends a Trickle ICE candidate to `bbb-webrtc-sfu`.
    pub async fn send_ice_candidate(
        &self,
        media_type: SfuMediaType,
        role: SfuRole,
        camera_id: Option<&str>,
        candidate: &str,
    ) -> Result<()> {
        let mut payload = json!({
            "id": "onIceCandidate",
            "type": media_type.as_str(),
            "role": role.as_str(),
            "candidate": {
                "candidate": candidate,
                "sdpMid": "0",
                "sdpMLineIndex": 0,
            }
        });
        if let Some(cid) = camera_id {
            payload["cameraId"] = json!(cid);
        }
        self.send_text(payload.to_string()).await?;
        Ok(())
    }

    /// Stops an active media stream on `bbb-webrtc-sfu`.
    pub async fn stop_media(
        &self,
        media_type: SfuMediaType,
        role: SfuRole,
        camera_id: Option<&str>,
    ) -> Result<()> {
        let mut payload = json!({
            "id": "stop",
            "type": media_type.as_str(),
            "role": role.as_str(),
        });
        if let Some(cid) = camera_id {
            payload["cameraId"] = json!(cid);
        }
        let _ = self.send_text_flushed(payload.to_string()).await;
        Ok(())
    }

    pub fn close(&self) {
        self.closed_intentionally.store(true, Ordering::Relaxed);
        self.task.abort();
    }
}

impl Drop for BbbSfuClient {
    fn drop(&mut self) {
        self.closed_intentionally.store(true, Ordering::Relaxed);
        self.task.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_start_entry_correlates_media_type_and_camera_id() {
        let (tx, _rx) = oneshot::channel();
        let video_entry = PendingStartEntry {
            media_type: "video",
            camera_id: Some("cam-alpha".into()),
            tx,
        };
        assert!(video_entry.matches(Some("video"), Some("cam-alpha")));
        assert!(video_entry.matches(Some("video"), None));
        assert!(!video_entry.matches(Some("video"), Some("cam-beta")));
        assert!(!video_entry.matches(Some("audio"), Some("cam-alpha")));
        assert!(!video_entry.matches(Some("screenshare"), None));

        let (tx2, _rx2) = oneshot::channel();
        let audio_entry = PendingStartEntry {
            media_type: "audio",
            camera_id: None,
            tx: tx2,
        };
        assert!(audio_entry.matches(Some("audio"), None));
        assert!(!audio_entry.matches(Some("video"), Some("cam-alpha")));
    }
}
