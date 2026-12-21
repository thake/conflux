//! Pure-Rust Matrix Client-Server API v3 + MSC4143 / MSC3401 MatrixRTC (Element Call) client.
//!
//! Handles `.well-known/matrix/client` discovery (`org.matrix.msc4143.rtc_foci`), user/guest
//! authentication, room creation/joining, `org.matrix.msc3401.call.member` RTC state events,
//! OpenID token exchange with `lk-jwt-service` (`POST /sfu/get`) for LiveKit SFU credentials,
//! and `/_matrix/client/v3/sync` long-polling for roster, timeline chat, and `m.reaction` events.

use crate::error::{MatrixError, Result};
use crate::url::MatrixCallUrl;
use chrono::{DateTime, Utc};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{Mutex, RwLock, broadcast};
use tracing::{debug, info, warn};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatrixState {
    Connecting,
    Connected,
    Left,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatrixParticipant {
    pub user_id: String,
    pub display_name: String,
    pub in_rtc_call: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatrixChatMessage {
    pub id: String,
    pub sender_id: String,
    pub sender_name: String,
    pub text: String,
    pub timestamp: DateTime<Utc>,
    pub is_self: bool,
}

#[derive(Debug, Clone)]
pub enum MatrixEvent {
    StateChanged(MatrixState),
    ParticipantJoined(MatrixParticipant),
    ParticipantUpdated(MatrixParticipant),
    ParticipantLeft {
        user_id: String,
    },
    ChatReceived(MatrixChatMessage),
    ReactionReceived {
        sender_id: String,
        sender_name: String,
        emoji: String,
    },
    Error(String),
}

#[derive(Debug, Clone)]
pub struct MatrixServerConfig {
    pub homeserver_url: String,
    pub livekit_service_url: Option<String>,
    pub versions: Vec<String>,
    pub server_reachable: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LiveKitSfuGrant {
    pub url: String,
    pub jwt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OpenIdToken {
    access_token: String,
    expires_in: u64,
    matrix_server_name: String,
    token_type: String,
}

#[derive(Default)]
struct SharedMatrixState {
    homeserver_url: String,
    access_token: String,
    user_id: String,
    device_id: String,
    display_name: String,
    room_id: String,
    last_event_id: Option<String>,
    livekit_grant: Option<LiveKitSfuGrant>,
    participants: HashMap<String, MatrixParticipant>,
}

struct ActiveMatrixSync(tokio::task::JoinHandle<()>);

impl Drop for ActiveMatrixSync {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[derive(Clone)]
pub struct MatrixClient {
    http: Client,
    events_tx: broadcast::Sender<MatrixEvent>,
    shared: Arc<RwLock<SharedMatrixState>>,
    sync_task: Arc<Mutex<Option<ActiveMatrixSync>>>,
}

impl MatrixClient {
    pub fn new() -> Result<Self> {
        let http = Client::builder()
            .connect_timeout(std::time::Duration::from_secs(12))
            .timeout(std::time::Duration::from_secs(30))
            .build()?;
        let (events_tx, _) = broadcast::channel(256);
        Ok(Self {
            http,
            events_tx,
            shared: Arc::new(RwLock::new(SharedMatrixState::default())),
            sync_task: Arc::new(Mutex::new(None)),
        })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<MatrixEvent> {
        self.events_tx.subscribe()
    }

    pub async fn livekit_grant(&self) -> Option<LiveKitSfuGrant> {
        self.shared.read().await.livekit_grant.clone()
    }

    pub async fn user_id(&self) -> String {
        self.shared.read().await.user_id.clone()
    }

    pub async fn room_id(&self) -> String {
        self.shared.read().await.room_id.clone()
    }

    pub async fn participants(&self) -> Vec<MatrixParticipant> {
        self.shared
            .read()
            .await
            .participants
            .values()
            .cloned()
            .collect()
    }

    /// Probes `/.well-known/matrix/client` (discovering `org.matrix.msc4143.rtc_foci`) and
    /// `/_matrix/client/versions`.
    pub async fn probe(&self, raw_url: &str) -> Result<(MatrixCallUrl, MatrixServerConfig)> {
        let parsed = MatrixCallUrl::parse(raw_url)?;
        let mut hs_url = parsed.homeserver_url.clone();
        let mut lk_svc_url = parsed.livekit_service_url.clone();
        let mut reachable = false;
        let mut versions = Vec::new();

        let wk_url = format!("{hs_url}/.well-known/matrix/client");
        if let Ok(resp) = self.http.get(&wk_url).send().await
            && resp.status().is_success()
            && let Ok(v) = resp.json::<Value>().await
        {
            reachable = true;
            if let Some(base) = v
                .pointer("/m.homeserver/base_url")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                hs_url = base.trim_end_matches('/').to_string();
            }
            if lk_svc_url.is_none()
                && let Some(foci) = v
                    .get("org.matrix.msc4143.rtc_foci")
                    .or_else(|| v.get("rtc_foci"))
                    .and_then(Value::as_array)
            {
                for f in foci {
                    if f.get("type").and_then(Value::as_str) == Some("livekit")
                        && let Some(u) = f.get("livekit_service_url").and_then(Value::as_str)
                    {
                        lk_svc_url = Some(u.trim_end_matches('/').to_string());
                        break;
                    }
                }
            }
        }

        let ver_url = format!("{hs_url}/_matrix/client/versions");
        if let Ok(resp) = self.http.get(&ver_url).send().await
            && resp.status().is_success()
            && let Ok(v) = resp.json::<Value>().await
        {
            reachable = true;
            if let Some(arr) = v.get("versions").and_then(Value::as_array) {
                versions = arr
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect();
            }
        }

        Ok((
            parsed,
            MatrixServerConfig {
                homeserver_url: hs_url,
                livekit_service_url: lk_svc_url,
                versions,
                server_reachable: reachable,
            },
        ))
    }

    pub async fn join(&self, raw_url: &str, display_name: &str) -> Result<LiveKitSfuGrant> {
        let (parsed, cfg) = self.probe(raw_url).await?;
        if !cfg.server_reachable {
            return Err(MatrixError::Protocol(format!(
                "Matrix homeserver unreachable at {}",
                cfg.homeserver_url
            )));
        }
        let _ = self
            .events_tx
            .send(MatrixEvent::StateChanged(MatrixState::Connecting));

        let hs = cfg.homeserver_url.clone();
        let name_clean = if display_name.trim().is_empty() {
            "Conflux".to_string()
        } else {
            display_name.trim().to_string()
        };

        // 1. Authenticate (use provided access_token or register ephemeral Matrix user)
        let (access_token, user_id, device_id) = if let Some(tok) = parsed.access_token.clone() {
            let whoami: Value = self
                .http
                .get(format!("{hs}/_matrix/client/v3/account/whoami"))
                .bearer_auth(&tok)
                .send()
                .await?
                .error_for_status()
                .map_err(|e| MatrixError::Auth(format!("whoami failed: {e}")))?
                .json()
                .await?;
            let uid = whoami
                .get("user_id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or(parsed.user_id.clone())
                .ok_or_else(|| MatrixError::Auth("whoami missing user_id".into()))?;
            let did = whoami
                .get("device_id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| {
                    format!("CONFLUX_{}", &Uuid::new_v4().simple().to_string()[..8])
                });
            (tok, uid, did)
        } else {
            self.register_ephemeral_user(&hs, &name_clean).await?
        };

        // Best-effort set display name on Matrix profile
        let _ = self
            .http
            .put(format!(
                "{hs}/_matrix/client/v3/profile/{}/displayname",
                percent_encode(&user_id)
            ))
            .bearer_auth(&access_token)
            .json(&json!({ "displayname": name_clean }))
            .send()
            .await;

        let server_name = user_id
            .split_once(':')
            .map(|(_, d)| d.to_string())
            .unwrap_or_else(|| parsed.host.clone());

        // 2. Join or create the Matrix room
        let room_id = self
            .resolve_or_create_room(&hs, &access_token, &parsed.room_ref, &server_name)
            .await?;
        info!(%user_id, %device_id, %room_id, "Joined Matrix room");

        // 3. Publish MSC3401/MSC4143 MatrixRTC `org.matrix.msc3401.call.member` state event
        let lk_svc = cfg.livekit_service_url.clone().ok_or_else(|| {
            MatrixError::Protocol(
                "Homeserver .well-known/matrix/client does not advertise org.matrix.msc4143.rtc_foci (livekit)"
                    .into(),
            )
        })?;
        let state_key = format!("_{user_id}_{device_id}_m.call");
        let call_member_body = json!({
            "application": "m.call",
            "call_id": "",
            "scope": "m.room",
            "device_id": device_id,
            "expires": 14_400_000,
            "focus_active": {
                "type": "livekit",
                "focus_selection": "oldest_membership"
            },
            "foci_preferred": [{
                "type": "livekit",
                "livekit_alias": room_id,
                "livekit_service_url": lk_svc,
            }]
        });
        let state_resp = self
            .http
            .put(format!(
                "{hs}/_matrix/client/v3/rooms/{}/state/org.matrix.msc3401.call.member/{}",
                percent_encode(&room_id),
                percent_encode(&state_key)
            ))
            .bearer_auth(&access_token)
            .json(&call_member_body)
            .send()
            .await?;
        let mut last_event_id = None;
        if state_resp.status().is_success() {
            if let Ok(v) = state_resp.json::<Value>().await {
                last_event_id = v
                    .get("event_id")
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
        } else {
            let status = state_resp.status();
            let txt = state_resp.text().await.unwrap_or_default();
            warn!(%status, body = %txt, "Publishing org.matrix.msc3401.call.member returned non-2xx");
        }

        // 4. Request Matrix OpenID token & exchange it at lk-jwt-service (`POST /sfu/get`)
        let openid: OpenIdToken = self
            .http
            .post(format!(
                "{hs}/_matrix/client/v3/user/{}/openid/request_token",
                percent_encode(&user_id)
            ))
            .bearer_auth(&access_token)
            .json(&json!({}))
            .send()
            .await?
            .error_for_status()
            .map_err(|e| MatrixError::Auth(format!("OpenID token request failed: {e}")))?
            .json()
            .await?;

        let sfu_resp = self
            .http
            .post(format!("{lk_svc}/sfu/get"))
            .json(&json!({
                "room": room_id,
                "openid_token": openid,
                "device_id": device_id,
            }))
            .send()
            .await?;
        if !sfu_resp.status().is_success() {
            let st = sfu_resp.status();
            let body = sfu_resp.text().await.unwrap_or_default();
            return Err(MatrixError::Auth(format!(
                "lk-jwt-service /sfu/get failed ({st}): {body}"
            )));
        }
        let grant: LiveKitSfuGrant = sfu_resp.json().await?;
        info!(sfu_url = %grant.url, %room_id, "Obtained MatrixRTC LiveKit SFU JWT from lk-jwt-service");

        {
            let mut s = self.shared.write().await;
            s.homeserver_url = hs.clone();
            s.access_token = access_token.clone();
            s.user_id = user_id.clone();
            s.device_id = device_id.clone();
            s.display_name = name_clean;
            s.room_id = room_id.clone();
            s.last_event_id = last_event_id;
            s.livekit_grant = Some(grant.clone());
            s.participants.clear();
        }

        // 5. Perform initial sync to populate current members & `since` token, then spawn long-poll loop.
        //    Pass only `(http, events_tx, shared)` (NOT `self`) so there is NO `Arc` cycle back to `sync_task`.
        let initial_since = sync_once_inner(&self.http, &self.events_tx, &self.shared, None, 0)
            .await
            .unwrap_or(None);
        let _ = self
            .events_tx
            .send(MatrixEvent::StateChanged(MatrixState::Connected));

        let http_bg = self.http.clone();
        let events_bg = self.events_tx.clone();
        let shared_bg = Arc::clone(&self.shared);
        let sync_handle = tokio::spawn(async move {
            let mut since = initial_since;
            let mut backoff_ms: u64 = 600;
            loop {
                match sync_once_inner(&http_bg, &events_bg, &shared_bg, since.as_deref(), 15_000)
                    .await
                {
                    Ok(next) => {
                        backoff_ms = 600;
                        if next.is_some() {
                            since = next;
                        }
                    }
                    Err(MatrixError::NotConnected) => break,
                    Err(MatrixError::Http(e))
                        if matches!(e.status().map(|s| s.as_u16()), Some(401) | Some(403)) =>
                    {
                        let msg = format!("Matrix /sync authentication failed: {e}");
                        warn!("{msg}");
                        let _ = events_bg.send(MatrixEvent::StateChanged(MatrixState::Failed(msg)));
                        break;
                    }
                    Err(e) => {
                        debug!(error = %e, backoff_ms, "Matrix /sync poll error; retrying");
                        tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
                        backoff_ms = (backoff_ms * 2).min(5_000);
                    }
                }
            }
        });
        // Replacing old `ActiveMatrixSync` aborts it immediately via `Drop`.
        *self.sync_task.lock().await = Some(ActiveMatrixSync(sync_handle));

        Ok(grant)
    }

    async fn register_ephemeral_user(
        &self,
        hs: &str,
        display_name: &str,
    ) -> Result<(String, String, String)> {
        let suffix = &Uuid::new_v4().simple().to_string()[..10];
        let username = format!("conflux_{suffix}");
        let password = format!("cfx_{}", Uuid::new_v4().simple());
        let resp = self
            .http
            .post(format!("{hs}/_matrix/client/v3/register"))
            .json(&json!({
                "username": username,
                "password": password,
                "initial_device_display_name": format!("Conflux ({display_name})"),
                "auth": { "type": "m.login.dummy" }
            }))
            .send()
            .await?;

        if resp.status().is_success() {
            let v: Value = resp.json().await?;
            let tok = v
                .get("access_token")
                .and_then(Value::as_str)
                .ok_or_else(|| MatrixError::Auth("register missing access_token".into()))?
                .to_string();
            let uid = v
                .get("user_id")
                .and_then(Value::as_str)
                .ok_or_else(|| MatrixError::Auth("register missing user_id".into()))?
                .to_string();
            let did = v
                .get("device_id")
                .and_then(Value::as_str)
                .unwrap_or("CONFLUX")
                .to_string();
            return Ok((tok, uid, did));
        }

        // Fallback to guest registration
        let guest_resp = self
            .http
            .post(format!("{hs}/_matrix/client/v3/register?kind=guest"))
            .json(&json!({}))
            .send()
            .await?;
        if !guest_resp.status().is_success() {
            let st = guest_resp.status();
            let txt = guest_resp.text().await.unwrap_or_default();
            return Err(MatrixError::Auth(format!(
                "Matrix user & guest registration failed ({st}): {txt}"
            )));
        }
        let v: Value = guest_resp.json().await?;
        let tok = v
            .get("access_token")
            .and_then(Value::as_str)
            .ok_or_else(|| MatrixError::Auth("guest register missing access_token".into()))?
            .to_string();
        let uid = v
            .get("user_id")
            .and_then(Value::as_str)
            .ok_or_else(|| MatrixError::Auth("guest register missing user_id".into()))?
            .to_string();
        let did = v
            .get("device_id")
            .and_then(Value::as_str)
            .unwrap_or("CONFLUX_GUEST")
            .to_string();
        Ok((tok, uid, did))
    }

    async fn resolve_or_create_room(
        &self,
        hs: &str,
        token: &str,
        room_ref: &str,
        server_name: &str,
    ) -> Result<String> {
        if room_ref.starts_with('!') || room_ref.starts_with('#') {
            let resp = self
                .http
                .post(format!(
                    "{hs}/_matrix/client/v3/join/{}",
                    percent_encode(room_ref)
                ))
                .bearer_auth(token)
                .json(&json!({}))
                .send()
                .await?;
            if resp.status().is_success() {
                let v: Value = resp.json().await?;
                if let Some(id) = v.get("room_id").and_then(Value::as_str) {
                    return Ok(id.to_string());
                }
            }
            return Err(MatrixError::Protocol(format!(
                "Failed to join Matrix room '{room_ref}'"
            )));
        }

        // Bare slug: try joining `#<slug>:<server_name>` first; if absent, create public call room
        let slug: String = room_ref
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect();
        let alias = format!("#{slug}:{server_name}");

        let join_resp = self
            .http
            .post(format!(
                "{hs}/_matrix/client/v3/join/{}",
                percent_encode(&alias)
            ))
            .bearer_auth(token)
            .json(&json!({}))
            .send()
            .await?;
        if join_resp.status().is_success() {
            let v: Value = join_resp.json().await?;
            if let Some(id) = v.get("room_id").and_then(Value::as_str) {
                return Ok(id.to_string());
            }
        }

        let create_resp = self
            .http
            .post(format!("{hs}/_matrix/client/v3/createRoom"))
            .bearer_auth(token)
            .json(&json!({
                "room_alias_name": slug,
                "name": room_ref,
                "preset": "public_chat",
                "visibility": "public",
                "power_level_content_override": {
                    "events_default": 0,
                    "events": {
                        "org.matrix.msc3401.call.member": 0,
                        "m.call.member": 0,
                        "m.reaction": 0
                    }
                }
            }))
            .send()
            .await?;
        if create_resp.status().is_success() {
            let v: Value = create_resp.json().await?;
            if let Some(id) = v.get("room_id").and_then(Value::as_str) {
                return Ok(id.to_string());
            }
        }

        // Handle concurrent create race (`M_ROOM_IN_USE`): retry join
        let retry_resp = self
            .http
            .post(format!(
                "{hs}/_matrix/client/v3/join/{}",
                percent_encode(&alias)
            ))
            .bearer_auth(token)
            .json(&json!({}))
            .send()
            .await?;
        if retry_resp.status().is_success() {
            let v: Value = retry_resp.json().await?;
            if let Some(id) = v.get("room_id").and_then(Value::as_str) {
                return Ok(id.to_string());
            }
        }

        Err(MatrixError::Protocol(format!(
            "Unable to create or join Matrix room alias '{alias}'"
        )))
    }

    pub async fn send_chat(&self, text: &str) -> Result<()> {
        let (hs, token, room_id) = {
            let s = self.shared.read().await;
            (
                s.homeserver_url.clone(),
                s.access_token.clone(),
                s.room_id.clone(),
            )
        };
        if token.is_empty() || room_id.is_empty() {
            return Err(MatrixError::NotConnected);
        }
        let txn = Uuid::new_v4().simple().to_string();
        let resp = self
            .http
            .put(format!(
                "{hs}/_matrix/client/v3/rooms/{}/send/m.room.message/{txn}",
                percent_encode(&room_id)
            ))
            .bearer_auth(&token)
            .json(&json!({
                "msgtype": "m.text",
                "body": text,
            }))
            .send()
            .await?
            .error_for_status()?;
        if let Ok(v) = resp.json::<Value>().await
            && let Some(eid) = v.get("event_id").and_then(Value::as_str)
        {
            self.shared.write().await.last_event_id = Some(eid.to_string());
        }
        Ok(())
    }

    pub async fn send_reaction(&self, emoji: &str) -> Result<()> {
        let (hs, token, room_id, rel_ev) = {
            let s = self.shared.read().await;
            (
                s.homeserver_url.clone(),
                s.access_token.clone(),
                s.room_id.clone(),
                s.last_event_id.clone(),
            )
        };
        if token.is_empty() || room_id.is_empty() {
            return Err(MatrixError::NotConnected);
        }
        let Some(target_ev) = rel_ev else {
            return Err(MatrixError::Protocol(
                "No Matrix room event available to attach reaction".into(),
            ));
        };
        let txn = Uuid::new_v4().simple().to_string();
        self.http
            .put(format!(
                "{hs}/_matrix/client/v3/rooms/{}/send/m.reaction/{txn}",
                percent_encode(&room_id)
            ))
            .bearer_auth(&token)
            .json(&json!({
                "m.relates_to": {
                    "rel_type": "m.annotation",
                    "event_id": target_ev,
                    "key": emoji
                }
            }))
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    pub async fn leave(&self) -> Result<()> {
        // Dropping `ActiveMatrixSync` aborts the background `/sync` task immediately.
        let _ = self.sync_task.lock().await.take();
        let (hs, token, room_id, uid, did) = {
            let s = self.shared.read().await;
            (
                s.homeserver_url.clone(),
                s.access_token.clone(),
                s.room_id.clone(),
                s.user_id.clone(),
                s.device_id.clone(),
            )
        };
        if !token.is_empty() && !room_id.is_empty() {
            // Clear our MSC3401 MatrixRTC membership state event
            let state_key = format!("_{uid}_{did}_m.call");
            let _ = self
                .http
                .put(format!(
                    "{hs}/_matrix/client/v3/rooms/{}/state/org.matrix.msc3401.call.member/{}",
                    percent_encode(&room_id),
                    percent_encode(&state_key)
                ))
                .bearer_auth(&token)
                .json(&json!({}))
                .send()
                .await;
            let _ = self
                .http
                .post(format!(
                    "{hs}/_matrix/client/v3/rooms/{}/leave",
                    percent_encode(&room_id)
                ))
                .bearer_auth(&token)
                .json(&json!({}))
                .send()
                .await;
        }
        let mut s = self.shared.write().await;
        s.access_token.clear();
        s.room_id.clear();
        s.last_event_id = None;
        s.participants.clear();
        s.livekit_grant = None;
        drop(s);
        let _ = self
            .events_tx
            .send(MatrixEvent::StateChanged(MatrixState::Left));
        Ok(())
    }
}

async fn sync_once_inner(
    http: &Client,
    events_tx: &broadcast::Sender<MatrixEvent>,
    shared: &Arc<RwLock<SharedMatrixState>>,
    since: Option<&str>,
    timeout_ms: u64,
) -> Result<Option<String>> {
    let (hs, token, target_room, my_uid) = {
        let s = shared.read().await;
        (
            s.homeserver_url.clone(),
            s.access_token.clone(),
            s.room_id.clone(),
            s.user_id.clone(),
        )
    };
    if token.is_empty() || target_room.is_empty() {
        return Err(MatrixError::NotConnected);
    }

    let mut url = format!("{hs}/_matrix/client/v3/sync?timeout={timeout_ms}");
    if let Some(tok) = since {
        url.push_str(&format!("&since={}", percent_encode(tok)));
    }

    let resp = http
        .get(&url)
        .bearer_auth(&token)
        .send()
        .await?
        .error_for_status()?;
    let body: Value = resp.json().await?;
    let next_batch = body
        .get("next_batch")
        .and_then(Value::as_str)
        .map(str::to_string);

    let Some(room_obj) = body
        .pointer("/rooms/join")
        .and_then(Value::as_object)
        .and_then(|m| m.get(&target_room))
    else {
        return Ok(next_batch);
    };

    let is_initial = since.is_none();
    let state_events = room_obj
        .pointer("/state/events")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let timeline_events = room_obj
        .pointer("/timeline/events")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    for (is_timeline, ev) in state_events
        .iter()
        .map(|e| (false, e))
        .chain(timeline_events.iter().map(|e| (true, e)))
    {
        let ev_type = ev.get("type").and_then(Value::as_str).unwrap_or("");
        let sender = ev.get("sender").and_then(Value::as_str).unwrap_or("");
        let ev_id = ev
            .get("event_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if is_timeline && ev_type == "m.room.message" && !ev_id.is_empty() {
            shared.write().await.last_event_id = Some(ev_id.clone());
        }

        match ev_type {
            "m.room.member" => {
                let uid = ev
                    .get("state_key")
                    .and_then(Value::as_str)
                    .unwrap_or(sender);
                if uid.is_empty() || uid == my_uid {
                    continue;
                }
                let membership = ev
                    .pointer("/content/membership")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if membership == "join" {
                    let dname = ev
                        .pointer("/content/displayname")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(uid)
                        .to_string();
                    let mut s = shared.write().await;
                    let in_rtc = s.participants.get(uid).is_some_and(|p| p.in_rtc_call);
                    let p = MatrixParticipant {
                        user_id: uid.to_string(),
                        display_name: dname,
                        in_rtc_call: in_rtc,
                    };
                    let existed = s.participants.insert(uid.to_string(), p.clone()).is_some();
                    drop(s);
                    let _ = events_tx.send(if existed {
                        MatrixEvent::ParticipantUpdated(p)
                    } else {
                        MatrixEvent::ParticipantJoined(p)
                    });
                } else if matches!(membership, "leave" | "ban")
                    && shared.write().await.participants.remove(uid).is_some()
                {
                    let _ = events_tx.send(MatrixEvent::ParticipantLeft {
                        user_id: uid.to_string(),
                    });
                }
            }
            "org.matrix.msc3401.call.member" => {
                if sender.is_empty() || sender == my_uid {
                    continue;
                }
                let content = ev.get("content").and_then(Value::as_object);
                let active = content.is_some_and(|obj| {
                    obj.get("application").and_then(Value::as_str).is_some()
                        || obj
                            .get("memberships")
                            .and_then(Value::as_array)
                            .is_some_and(|a| !a.is_empty())
                });
                let mut s = shared.write().await;
                let entry =
                    s.participants
                        .entry(sender.to_string())
                        .or_insert_with(|| MatrixParticipant {
                            user_id: sender.to_string(),
                            display_name: sender.to_string(),
                            in_rtc_call: active,
                        });
                entry.in_rtc_call = active;
                let p = entry.clone();
                drop(s);
                let _ = events_tx.send(MatrixEvent::ParticipantUpdated(p));
            }
            "m.room.message" => {
                if is_initial {
                    continue;
                }
                let body_text = ev
                    .pointer("/content/body")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if body_text.is_empty() {
                    continue;
                }
                let sender_name = {
                    let s = shared.read().await;
                    if sender == my_uid {
                        s.display_name.clone()
                    } else {
                        s.participants
                            .get(sender)
                            .map(|p| p.display_name.clone())
                            .unwrap_or_else(|| sender.to_string())
                    }
                };
                let ts = ev
                    .get("origin_server_ts")
                    .and_then(Value::as_i64)
                    .and_then(DateTime::from_timestamp_millis)
                    .unwrap_or_else(Utc::now);
                let _ = events_tx.send(MatrixEvent::ChatReceived(MatrixChatMessage {
                    id: if ev_id.is_empty() {
                        Uuid::new_v4().to_string()
                    } else {
                        ev_id
                    },
                    sender_id: sender.to_string(),
                    sender_name,
                    text: body_text,
                    timestamp: ts,
                    is_self: sender == my_uid,
                }));
            }
            "m.reaction" => {
                if is_initial {
                    continue;
                }
                if let Some(emoji) = ev
                    .pointer("/content/m.relates_to/key")
                    .and_then(Value::as_str)
                    .filter(|k| !k.is_empty())
                {
                    let sender_name = {
                        let s = shared.read().await;
                        s.participants
                            .get(sender)
                            .map(|p| p.display_name.clone())
                            .unwrap_or_else(|| sender.to_string())
                    };
                    let _ = events_tx.send(MatrixEvent::ReactionReceived {
                        sender_id: sender.to_string(),
                        sender_name,
                        emoji: emoji.to_string(),
                    });
                }
            }
            _ => {}
        }
    }

    Ok(next_batch)
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn dropping_matrix_client_without_leave_aborts_sync_task_and_drops_state() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let sync_hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&sync_hits);
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let hits = Arc::clone(&hits_bg);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let body = if first_line.contains("/_matrix/client/v3/sync") {
                        hits.fetch_add(1, Ordering::Relaxed);
                        r#"{"next_batch":"s1","rooms":{"join":{}}}"#.to_string()
                    } else if first_line.contains("/.well-known/matrix/client") {
                        format!(
                            r#"{{"m.homeserver":{{"base_url":"http://127.0.0.1:{port}"}},"org.matrix.msc4143.rtc_foci":[{{"type":"livekit","livekit_service_url":"http://127.0.0.1:{port}"}}]}}"#
                        )
                    } else if first_line.contains("/_matrix/client/v3/register") {
                        r#"{"user_id":"@u:local","access_token":"tok","device_id":"DEV1"}"#
                            .to_string()
                    } else if first_line.contains("/_matrix/client/v3/join/") {
                        r#"{"room_id":"!r1:local"}"#.to_string()
                    } else if first_line.contains("/openid/request_token") {
                        r#"{"access_token":"oid","expires_in":3600,"matrix_server_name":"local","token_type":"Bearer"}"#.to_string()
                    } else if first_line.contains("/sfu/get") {
                        r#"{"url":"ws://127.0.0.1:7880","jwt":"jwt123"}"#.to_string()
                    } else {
                        r#"{"event_id":"$ev1"}"#.to_string()
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let client = MatrixClient::new().unwrap();
        let weak_shared = Arc::downgrade(&client.shared);
        let url = format!("http://127.0.0.1:{port}/room/leak-test");
        client
            .join(&url, "LeakCheck")
            .await
            .expect("join mock matrix");
        assert!(sync_hits.load(Ordering::Relaxed) >= 1);

        // Drop `MatrixClient` WITHOUT calling `leave()` — `ActiveMatrixSync::drop` must abort
        // `/sync` immediately and break any `Arc` cycle so `SharedMatrixState` is freed!
        drop(client);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(500);
        while tokio::time::Instant::now() < deadline && weak_shared.upgrade().is_some() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(
            weak_shared.upgrade().is_none(),
            "MatrixClient::shared leaked after drop (Arc reference cycle or orphaned sync_task)"
        );
        let hits_after_drop = sync_hits.load(Ordering::Relaxed);
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        assert_eq!(
            sync_hits.load(Ordering::Relaxed),
            hits_after_drop,
            "Orphaned Matrix /sync task continued polling after MatrixClient drop"
        );
        server.abort();
    }
}
