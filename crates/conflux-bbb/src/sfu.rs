//! BigBlueButton 3.0+ `bbb-webrtc-sfu` WebSocket media signaling client (`/bbb-webrtc-sfu`).
//!
//! Pure-Rust signaling layer that negotiates standard WebRTC SDP Offer/Answer and Trickle ICE
//! with `bbb-webrtc-sfu` (backed by mediasoup or LiveKit) for:
//! - Full-duplex Opus audio (`type: "audio"`)
//! - Outbound webcam & inbound multi-participant webcams (`type: "video"`)
//! - Outbound & inbound screen sharing (`type: "screenshare"`)

use crate::error::{BbbError, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc, oneshot, Mutex};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info, warn};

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
    Share,
    Viewer,
    Send,
    Recv,
}

impl SfuRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SendRecv => "sendrecv",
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
    },
    Error {
        code: i64,
        reason: String,
    },
}

type PendingStart = Arc<Mutex<Option<oneshot::Sender<Result<String>>>>>;

/// Live WebSocket signaling client to BigBlueButton's `/bbb-webrtc-sfu` endpoint.
pub struct BbbSfuClient {
    ws_tx: mpsc::Sender<String>,
    pending_start: PendingStart,
    events_tx: broadcast::Sender<SfuEvent>,
    task: tokio::task::JoinHandle<()>,
}

impl BbbSfuClient {
    pub async fn connect(ws_sfu_url: &str, session_token: &str) -> Result<Self> {
        let mut req = ws_sfu_url
            .into_client_request()
            .map_err(|e| BbbError::WebSocket(format!("Invalid SFU WS URL: {e}")))?;
        req.headers_mut().insert(
            "X-Session-Token",
            HeaderValue::from_str(session_token)
                .map_err(|e| BbbError::WebSocket(format!("Invalid SFU token header: {e}")))?,
        );

        let (ws_stream, _) = tokio_tungstenite::connect_async(req)
            .await
            .map_err(|e| BbbError::WebSocket(format!("bbb-webrtc-sfu connect failed: {e}")))?;
        let (mut ws_sink, mut ws_source) = ws_stream.split();

        let (ws_tx, mut ws_rx) = mpsc::channel::<String>(64);
        let pending_start: PendingStart = Arc::new(Mutex::new(None));
        let pending_bg = Arc::clone(&pending_start);
        let (events_tx, _) = broadcast::channel(128);
        let events_bg = events_tx.clone();

        info!(url = ws_sfu_url, "Connected to bbb-webrtc-sfu WebSocket");

        let task = tokio::spawn(async move {
            let mut ping_interval = tokio::time::interval(std::time::Duration::from_secs(15));
            loop {
                tokio::select! {
                    _ = ping_interval.tick() => {
                        let _ = ws_sink.send(Message::Text(json!({ "id": "ping" }).to_string().into())).await;
                    }
                    Some(out) = ws_rx.recv() => {
                        if ws_sink.send(Message::Text(out.into())).await.is_err() {
                            break;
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
                                            if let Some(tx) = pending_bg.lock().await.take() {
                                                match ans {
                                                    Some(sdp) => { let _ = tx.send(Ok(sdp)); }
                                                    None => {
                                                        let _ = tx.send(Err(BbbError::WebSocket(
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
                                            let _ = events_bg.send(SfuEvent::PlayStart {
                                                media_type: v.get("type").and_then(Value::as_str).unwrap_or("").to_string(),
                                            });
                                        }
                                        "error" => {
                                            let code = v.get("code").and_then(Value::as_i64).unwrap_or(-1);
                                            let reason = v.get("reason").and_then(Value::as_str).unwrap_or("unknown").to_string();
                                            if let Some(tx) = pending_bg.lock().await.take() {
                                                let _ = tx.send(Err(BbbError::WebSocket(format!("SFU error {code}: {reason}"))));
                                            }
                                            let _ = events_bg.send(SfuEvent::Error { code, reason });
                                        }
                                        "pong" => { debug!("bbb-webrtc-sfu pong"); }
                                        _ => {}
                                    }
                                }
                            }
                            Some(Ok(Message::Close(_))) | None => break,
                            Some(Err(e)) => {
                                warn!(error = %e, "bbb-webrtc-sfu WS read error");
                                break;
                            }
                            _ => {}
                        }
                    }
                }
            }
        });

        Ok(Self {
            ws_tx,
            pending_start,
            events_tx,
            task,
        })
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
        let (tx, rx) = oneshot::channel();
        *self.pending_start.lock().await = Some(tx);

        let mut payload = json!({
            "id": "start",
            "type": media_type.as_str(),
            "role": role.as_str(),
            "sdpOffer": sdp_offer,
        });
        if let Some(cid) = camera_id {
            payload["cameraId"] = json!(cid);
        }

        self.ws_tx
            .send(payload.to_string())
            .await
            .map_err(|_| BbbError::NotConnected)?;

        tokio::time::timeout(std::time::Duration::from_secs(10), rx)
            .await
            .map_err(|_| BbbError::WebSocket("bbb-webrtc-sfu startResponse timed out".into()))?
            .map_err(|_| BbbError::WebSocket("bbb-webrtc-sfu channel closed".into()))?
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
        self.ws_tx
            .send(payload.to_string())
            .await
            .map_err(|_| BbbError::NotConnected)?;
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
        let _ = self.ws_tx.send(payload.to_string()).await;
        Ok(())
    }

    pub fn close(&self) {
        self.task.abort();
    }
}

impl Drop for BbbSfuClient {
    fn drop(&mut self) {
        self.task.abort();
    }
}
