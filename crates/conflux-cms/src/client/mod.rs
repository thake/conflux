mod push;
mod transport;
use transport::*;
#[cfg(test)]
mod tests;

pub use push::build_default_stream_selection;
use push::{PushAction, handle_server_push};

use crate::error::{CmsError, Result};
use crate::types::{
    CmsCallInfo, CmsChatMessage, CmsConfiguration, CmsEvent, CmsIceCandidate, CmsJoinResponse,
    CmsJwtClaims, CmsOfferStream, CmsParticipant, CmsSessionState, CmsStreamAdvertisement,
    CmsStreamPurpose, CmsStreamSelection, CmsTurnServer,
};
use crate::url::CmsMeetingUrl;
use base64::Engine;
use chrono::{DateTime, Utc};
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{Mutex, RwLock, broadcast, mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tracing::{debug, info, warn};

/// Typed WS JSON-RPC envelope preserving JavaScript insertion key order (`requestId` first).
#[derive(Serialize)]
struct CmsWsRequest<'a> {
    #[serde(rename = "requestId")]
    request_id: u64,
    #[serde(rename = "http-method")]
    http_method: &'a str,
    path: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<Value>,
}

/// Typed `POST /api/join` body preserving browser key order.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CmsJoinRequest<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    numeric_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    uri: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    secret: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    passcode: Option<&'a str>,
    display_name: &'a str,
    trace: bool,
    user_agent: &'a str,
}

/// Result of probing a Cisco Meeting Server Web Bridge 3 host without joining.
#[derive(Debug, Clone)]
pub struct CmsProbeInfo {
    pub origin: String,
    pub meeting_label: String,
    pub server_version: Option<String>,
    pub brand_title: Option<String>,
    pub guest_access: Option<bool>,
    pub configuration_reachable: bool,
}

#[derive(Debug)]
struct RpcResponse {
    status: u16,
    data: Value,
}

enum OutboundCmd {
    Rpc {
        request_id: u64,
        payload: String,
        reply: oneshot::Sender<Result<RpcResponse>>,
    },
    Close(oneshot::Sender<()>),
}

/// Active Cisco Meeting Server (CMS) Web Bridge 3 signaling client.
pub struct CmsClient {
    url: CmsMeetingUrl,
    claims: Arc<RwLock<CmsJwtClaims>>,
    turn_servers: Arc<RwLock<Vec<CmsTurnServer>>>,
    next_request_id: AtomicU64,
    last_media_status: Mutex<Option<(bool, bool, bool)>>,
    outbound_tx: mpsc::Sender<OutboundCmd>,
    events_tx: broadcast::Sender<CmsEvent>,
    locally_closed: Arc<AtomicBool>,
    ws_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl CmsClient {
    /// Probes a CMS Web Bridge 3 server (`GET /` cookie prime, then `GET /api/configuration`)
    /// without joining a call.
    pub async fn probe(raw_url: &str) -> Result<CmsProbeInfo> {
        let parsed = CmsMeetingUrl::parse(raw_url)?;
        let http = build_http_client()?;
        // Prime `CMSINITIAL` cookie via document navigation `GET /` first (matching browser order).
        let _ = prime_landing_cookie(&http, &parsed.origin).await;
        let cfg_url = format!("{}/api/configuration", parsed.origin);
        let referer = format!("{}/", parsed.origin);
        let resp = http
            .get(&cfg_url)
            .header(reqwest::header::REFERER, &referer)
            .header("Sec-Fetch-Site", "same-origin")
            .header("Sec-Fetch-Mode", "cors")
            .header("Sec-Fetch-Dest", "empty")
            .timeout(Duration::from_secs(6))
            .send()
            .await
            .map_err(|e| CmsError::Http(format!("GET {cfg_url} failed: {e}")))?;

        if !resp.status().is_success() {
            return Err(CmsError::Http(format!(
                "GET {cfg_url} returned HTTP {}",
                resp.status().as_u16()
            )));
        }

        let raw_text = resp
            .text()
            .await
            .map_err(|e| CmsError::Http(format!("reading /api/configuration failed: {e}")))?;

        let cfg = decode_configuration(&raw_text).unwrap_or_default();
        Ok(CmsProbeInfo {
            origin: parsed.origin.clone(),
            meeting_label: parsed.meeting_label().to_string(),
            server_version: cfg.server_version,
            brand_title: cfg.brand_title,
            guest_access: cfg.guest_access,
            configuration_reachable: true,
        })
    }

    /// Joins a CMS Web Bridge 3 meeting via `POST /api/join` and authenticates on `/websockify/`.
    pub async fn join(
        raw_url: &str,
        display_name: &str,
    ) -> Result<(Self, broadcast::Receiver<CmsEvent>)> {
        let parsed = CmsMeetingUrl::parse(raw_url)?;
        let http = build_http_client()?;
        let effective_name = if !display_name.trim().is_empty() {
            display_name.trim().to_string()
        } else if let Some(url_name) = &parsed.display_name {
            url_name.clone()
        } else {
            "Guest".to_string()
        };

        let (join_data, cookie_header) = perform_http_join(&http, &parsed, &effective_name).await?;

        let claims = CmsJwtClaims::decode_unverified(&join_data.jwt);
        info!(
            call_guid = %claims.call_guid,
            participant_guid = %claims.participant_guid,
            turn_servers = join_data.turn_servers.len(),
            "CMS /api/join succeeded; connecting /websockify/"
        );

        let (events_tx, events_rx) = broadcast::channel::<CmsEvent>(256);
        let (outbound_tx, outbound_rx) = mpsc::channel::<OutboundCmd>(128);
        let locally_closed = Arc::new(AtomicBool::new(false));
        let claims_arc = Arc::new(RwLock::new(claims));
        let turn_servers_arc = Arc::new(RwLock::new(join_data.turn_servers));

        // Step 3: Open initial WebSocket & authenticate synchronously so join() fails fast on auth error.
        let ws_url = parsed.ws_url();
        let mut ws_stream = connect_ws(&ws_url, &parsed.origin, cookie_header.as_deref()).await?;
        authenticate_ws(&mut ws_stream, &join_data.jwt, 1).await?;

        let _ = events_tx.send(CmsEvent::StateChanged(CmsSessionState::Connected));

        let ws_task = tokio::spawn(run_ws_session(WsSessionParams {
            ws: ws_stream,
            ws_url,
            parsed_url: parsed.clone(),
            display_name: effective_name,
            http,
            cookie_header,
            initial_jwt: join_data.jwt,
            claims: Arc::clone(&claims_arc),
            turn_servers: Arc::clone(&turn_servers_arc),
            outbound_rx,
            events_tx: events_tx.clone(),
            locally_closed: Arc::clone(&locally_closed),
        }));

        let client = Self {
            url: parsed,
            claims: claims_arc,
            turn_servers: turn_servers_arc,
            next_request_id: AtomicU64::new(2),
            last_media_status: Mutex::new(None),
            outbound_tx,
            events_tx,
            locally_closed,
            ws_task: Mutex::new(Some(ws_task)),
        };
        Ok((client, events_rx))
    }

    pub fn url(&self) -> &CmsMeetingUrl {
        &self.url
    }

    pub async fn turn_servers(&self) -> Vec<CmsTurnServer> {
        self.turn_servers.read().await.clone()
    }

    pub async fn claims(&self) -> CmsJwtClaims {
        self.claims.read().await.clone()
    }

    pub async fn self_participant_guid(&self) -> String {
        self.claims.read().await.participant_guid.clone()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<CmsEvent> {
        self.events_tx.subscribe()
    }

    /// Sends a Unified Plan WebRTC SDP offer (`POST /api/call/description/offer`).
    pub async fn send_offer(
        &self,
        sdp: &str,
        candidates: &[CmsIceCandidate],
        streams: &[CmsOfferStream],
    ) -> Result<()> {
        let body = json!({
            "SDP": sdp,
            "candidates": candidates,
            "isUnifiedPlan": true,
            "streams": streams,
        });
        self.send_rpc("POST", "/api/call/description/offer", Some(body))
            .await?;
        Ok(())
    }

    /// Sends trickled ICE candidates (`POST /api/call/description/candidates`).
    pub async fn send_ice_candidates(&self, candidates: &[CmsIceCandidate]) -> Result<()> {
        if candidates.is_empty() {
            return Ok(());
        }
        let body = json!({ "candidates": candidates });
        self.send_rpc("POST", "/api/call/description/candidates", Some(body))
            .await?;
        Ok(())
    }

    /// Sends desired remote stream layout & resolution (`POST /api/call/streams/selection`).
    pub async fn send_stream_selection(&self, streams: &[CmsStreamSelection]) -> Result<()> {
        let body = json!({ "streams": streams });
        self.send_rpc("POST", "/api/call/streams/selection", Some(body))
            .await?;
        Ok(())
    }

    /// Sends media mute state (`POST /api/call/status`), skipping redundant identical updates.
    pub async fn set_media_status(
        &self,
        audio_muted: bool,
        video_muted: bool,
        extended_audio_muted: bool,
    ) -> Result<()> {
        let next_state = (audio_muted, video_muted, extended_audio_muted);
        {
            let guard = self.last_media_status.lock().await;
            if *guard == Some(next_state) {
                return Ok(());
            }
        }
        let body = json!({
            "audioMuted": audio_muted,
            "videoMuted": video_muted,
            "extendedAudioMuted": extended_audio_muted,
        });
        self.send_rpc("POST", "/api/call/status", Some(body))
            .await?;
        *self.last_media_status.lock().await = Some(next_state);
        Ok(())
    }

    /// Sends a public chat message (`POST /api/call/messageBoard`).
    pub async fn send_chat(&self, body_text: &str) -> Result<()> {
        let body = json!({ "body": body_text });
        self.send_rpc("POST", "/api/call/messageBoard", Some(body))
            .await?;
        Ok(())
    }

    /// Raises or lowers the local participant's hand (`PUT /api/call/participants/{selfGuid}`).
    pub async fn set_hand_raised(&self, raised: bool) -> Result<()> {
        let guid = self.self_participant_guid().await;
        if guid.is_empty() {
            return Err(CmsError::Protocol(
                "cannot toggle hand status: participantGuid not yet known".into(),
            ));
        }
        let path = format!("/api/call/participants/{guid}");
        let body = json!({ "handStatus": if raised { "raised" } else { "lowered" } });
        self.send_rpc("PUT", &path, Some(body)).await?;
        Ok(())
    }

    /// Host moderation: mutes or unmutes a participant (`PUT /api/call/participants/{guid}`).
    pub async fn mute_participant(&self, participant_guid: &str, muted: bool) -> Result<()> {
        let path = format!("/api/call/participants/{participant_guid}");
        self.send_rpc("PUT", &path, Some(json!({ "audioMuted": muted })))
            .await?;
        Ok(())
    }

    /// Host moderation: admits (`PUT awaitingActivation=false`) or denies (`DELETE`) a lobby guest.
    pub async fn admit_lobby_participant(&self, participant_guid: &str, allow: bool) -> Result<()> {
        let path = format!("/api/call/participants/{participant_guid}");
        if allow {
            self.send_rpc("PUT", &path, Some(json!({ "awaitingActivation": false })))
                .await?;
        } else {
            self.send_rpc("DELETE", &path, None).await?;
        }
        Ok(())
    }

    /// Host moderation: disconnects / removes a participant (`DELETE /api/call/participants/{guid}`).
    pub async fn remove_participant(&self, participant_guid: &str) -> Result<()> {
        let path = format!("/api/call/participants/{participant_guid}");
        self.send_rpc("DELETE", &path, None).await?;
        Ok(())
    }

    /// Host moderation: spotlights / marks a participant as important (`PUT /api/call/participants/{guid}`).
    pub async fn set_participant_important(
        &self,
        participant_guid: &str,
        important: bool,
    ) -> Result<()> {
        let path = format!("/api/call/participants/{participant_guid}");
        self.send_rpc("PUT", &path, Some(json!({ "isImportant": important })))
            .await?;
        Ok(())
    }

    /// Host moderation: locks or unlocks the CMS meeting room (`PUT /api/call/info/`).
    pub async fn set_call_locked(&self, locked: bool) -> Result<()> {
        self.send_rpc("PUT", "/api/call/info/", Some(json!({ "locked": locked })))
            .await?;
        Ok(())
    }

    /// Gracefully leaves the CMS meeting (`POST /api/call/session/end`).
    ///
    /// Note: `DELETE /api/call` ends the entire conference for all participants (host-only),
    /// whereas `POST /api/call/session/end` leaves only our own session cleanly.
    pub async fn leave(&self) -> Result<()> {
        self.locally_closed.store(true, Ordering::SeqCst);
        let _ = tokio::time::timeout(
            Duration::from_secs(3),
            self.send_rpc("POST", "/api/call/session/end", None),
        )
        .await;
        // Send a clean RFC 6455 Close(1000 Normal Closure) frame before tearing down the socket.
        let (close_tx, close_rx) = oneshot::channel();
        if self
            .outbound_tx
            .send(OutboundCmd::Close(close_tx))
            .await
            .is_ok()
        {
            let _ = tokio::time::timeout(Duration::from_millis(500), close_rx).await;
        }
        if let Some(handle) = self.ws_task.lock().await.take() {
            handle.abort();
        }
        let _ = self
            .events_tx
            .send(CmsEvent::StateChanged(CmsSessionState::Disconnected {
                reason: Some("Left meeting".into()),
            }));
        Ok(())
    }

    async fn send_rpc(&self, method: &str, path: &str, data: Option<Value>) -> Result<RpcResponse> {
        let request_id = self.next_request_id.fetch_add(1, Ordering::Relaxed);
        let payload = serde_json::to_string(&CmsWsRequest {
            request_id,
            http_method: method,
            path,
            data,
        })
        .map_err(|e| CmsError::Protocol(format!("serializing CMS WS RPC failed: {e}")))?;
        let (tx, rx) = oneshot::channel();
        self.outbound_tx
            .send(OutboundCmd::Rpc {
                request_id,
                payload,
                reply: tx,
            })
            .await
            .map_err(|_| CmsError::WebSocket("CMS signaling session is closed".into()))?;

        let resp = tokio::time::timeout(Duration::from_secs(10), rx)
            .await
            .map_err(|_| CmsError::WebSocket(format!("CMS RPC timeout on {method} {path}")))?
            .map_err(|_| CmsError::WebSocket("CMS signaling task terminated".into()))??;

        if !(200..300).contains(&resp.status) {
            return Err(CmsError::Signaling {
                status: resp.status,
                message: resp.data.to_string(),
            });
        }
        Ok(resp)
    }
}

impl Drop for CmsClient {
    fn drop(&mut self) {
        self.locally_closed.store(true, Ordering::SeqCst);
        if let Ok(mut guard) = self.ws_task.try_lock()
            && let Some(h) = guard.take()
        {
            h.abort();
        }
    }
}
