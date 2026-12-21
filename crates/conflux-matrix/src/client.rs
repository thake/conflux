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
    pub hand_raised: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatrixPollOption {
    pub index: u32,
    pub answer_id: String,
    pub label: String,
    pub votes: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatrixPoll {
    pub id: String,
    pub question: String,
    pub options: Vec<MatrixPollOption>,
    pub ended: bool,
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
    TypingStatus {
        participant_name: String,
        is_typing: bool,
    },
    PollUpdated(Option<MatrixPoll>),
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
    polls: HashMap<String, MatrixPoll>,
    /// `poll_id -> (voter_user_id -> selected answer IDs)` for MSC3381 latest-vote-wins tallying.
    poll_voters: HashMap<String, HashMap<String, Vec<String>>>,
    typing_users: std::collections::HashSet<String>,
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

        // Reject plaintext HTTP for non-loopback endpoints before transmitting Bearer/OpenID credentials
        let is_secure_or_loopback = |raw_u: &str| -> bool {
            url::Url::parse(raw_u).ok().is_some_and(|u| {
                u.scheme() == "https"
                    || (u.scheme() == "http"
                        && u.host_str().is_some_and(|h| {
                            let h = h.trim_matches(['[', ']']);
                            h.eq_ignore_ascii_case("localhost") || h == "127.0.0.1" || h == "::1"
                        }))
            })
        };
        if !is_secure_or_loopback(&hs) {
            return Err(MatrixError::Auth(
                "Refusing to send Matrix credentials over plaintext http:// to a non-loopback homeserver"
                    .into(),
            ));
        }
        if !is_secure_or_loopback(&lk_svc) {
            return Err(MatrixError::Auth(
                "Refusing to send Matrix OpenID token over plaintext http:// to a non-loopback LiveKit JWT service"
                    .into(),
            ));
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
            let friendly = serde_json::from_str::<Value>(&txt)
                .ok()
                .and_then(|v| {
                    let msg = v.get("error").and_then(Value::as_str)?;
                    Some(msg.to_string())
                })
                .unwrap_or_else(|| format!("HTTP {st}"));
            return Err(MatrixError::Auth(format!(
                "Matrix server rejected guest access ({friendly}). Provide a Matrix access token (?token=...) or use a server with guest registration enabled."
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

    /// Sends a Matrix `m.typing` ephemeral indicator (`PUT /rooms/{roomId}/typing/{userId}`).
    pub async fn send_typing(&self, typing: bool, timeout_ms: u64) -> Result<()> {
        let (hs, token, room_id, uid) = {
            let s = self.shared.read().await;
            (
                s.homeserver_url.clone(),
                s.access_token.clone(),
                s.room_id.clone(),
                s.user_id.clone(),
            )
        };
        if token.is_empty() || room_id.is_empty() || uid.is_empty() {
            return Err(MatrixError::NotConnected);
        }
        let body = if typing {
            json!({ "typing": true, "timeout": timeout_ms.max(3_000) })
        } else {
            json!({ "typing": false })
        };
        self.http
            .put(format!(
                "{hs}/_matrix/client/v3/rooms/{}/typing/{}",
                percent_encode(&room_id),
                percent_encode(&uid)
            ))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    /// Publishes an Element Call hand-raise state event (`org.matrix.msc4143.raise_hand`).
    pub async fn set_raise_hand(&self, raised: bool) -> Result<()> {
        let (hs, token, room_id, uid) = {
            let s = self.shared.read().await;
            (
                s.homeserver_url.clone(),
                s.access_token.clone(),
                s.room_id.clone(),
                s.user_id.clone(),
            )
        };
        if token.is_empty() || room_id.is_empty() || uid.is_empty() {
            return Err(MatrixError::NotConnected);
        }
        let body = if raised {
            json!({
                "raised": true,
                "timestamp": Utc::now().timestamp_millis(),
            })
        } else {
            json!({ "raised": false })
        };
        self.http
            .put(format!(
                "{hs}/_matrix/client/v3/rooms/{}/state/org.matrix.msc4143.raise_hand/{}",
                percent_encode(&room_id),
                percent_encode(&uid)
            ))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    /// Creates a live MSC3381 Matrix poll (`org.matrix.msc3381.poll.start`).
    pub async fn create_poll(&self, question: &str, options: &[String]) -> Result<String> {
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
        let clean_q = question.trim();
        let answers: Vec<Value> = options
            .iter()
            .enumerate()
            .filter_map(|(idx, opt)| {
                let t = opt.trim();
                if t.is_empty() {
                    None
                } else {
                    Some(json!({
                        "id": format!("opt-{idx}"),
                        "org.matrix.msc1767.text": t,
                        "m.text": t,
                    }))
                }
            })
            .collect();
        if clean_q.is_empty() || answers.is_empty() {
            return Err(MatrixError::Protocol(
                "Poll requires a question and at least one option".into(),
            ));
        }
        let txn = Uuid::new_v4().simple().to_string();
        let fallback_lines: Vec<String> = options
            .iter()
            .enumerate()
            .map(|(i, o)| format!("{}. {}", i + 1, o.trim()))
            .collect();
        let payload = json!({
            "org.matrix.msc3381.poll.start": {
                "question": {
                    "org.matrix.msc1767.text": clean_q,
                    "m.text": clean_q,
                    "body": clean_q,
                },
                "kind": "org.matrix.msc3381.poll.disclosed",
                "max_selections": 1,
                "answers": answers,
            },
            "org.matrix.msc1767.text": format!("{clean_q}\n{}", fallback_lines.join("\n")),
        });
        let resp = self
            .http
            .put(format!(
                "{hs}/_matrix/client/v3/rooms/{}/send/org.matrix.msc3381.poll.start/{txn}",
                percent_encode(&room_id)
            ))
            .bearer_auth(&token)
            .json(&payload)
            .send()
            .await?
            .error_for_status()?;
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        let event_id = body
            .get("event_id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or(txn);
        if let Some(poll) = parse_matrix_poll_start(&event_id, &payload) {
            self.shared
                .write()
                .await
                .polls
                .insert(event_id.clone(), poll.clone());
            let _ = self.events_tx.send(MatrixEvent::PollUpdated(Some(poll)));
        }
        Ok(event_id)
    }

    /// Votes in an MSC3381 Matrix poll (`org.matrix.msc3381.poll.response`).
    pub async fn vote_poll(&self, poll_id: &str, option_indices: &[u32]) -> Result<()> {
        let (hs, token, room_id, answer_ids, uid) = {
            let s = self.shared.read().await;
            let ids: Vec<String> = if let Some(poll) = s.polls.get(poll_id) {
                option_indices
                    .iter()
                    .filter_map(|idx| {
                        poll.options
                            .iter()
                            .find(|o| o.index == *idx)
                            .map(|o| o.answer_id.clone())
                    })
                    .collect()
            } else {
                option_indices
                    .iter()
                    .map(|idx| format!("opt-{idx}"))
                    .collect()
            };
            (
                s.homeserver_url.clone(),
                s.access_token.clone(),
                s.room_id.clone(),
                ids,
                s.user_id.clone(),
            )
        };
        if token.is_empty() || room_id.is_empty() {
            return Err(MatrixError::NotConnected);
        }
        let txn = Uuid::new_v4().simple().to_string();
        self.http
            .put(format!(
                "{hs}/_matrix/client/v3/rooms/{}/send/org.matrix.msc3381.poll.response/{txn}",
                percent_encode(&room_id)
            ))
            .bearer_auth(&token)
            .json(&json!({
                "m.relates_to": {
                    "rel_type": "m.reference",
                    "event_id": poll_id,
                },
                "org.matrix.msc3381.poll.response": {
                    "answers": answer_ids,
                }
            }))
            .send()
            .await?
            .error_for_status()?;
        let updated = {
            let mut guard = self.shared.write().await;
            let s = &mut *guard;
            let voters = s.poll_voters.entry(poll_id.to_string()).or_default();
            if let Some(poll) = s.polls.get_mut(poll_id) {
                apply_matrix_poll_response(poll, voters, &uid, &answer_ids);
                Some(poll.clone())
            } else {
                None
            }
        };
        if let Some(p) = updated {
            let _ = self.events_tx.send(MatrixEvent::PollUpdated(Some(p)));
        }
        Ok(())
    }

    /// Closes an MSC3381 Matrix poll (`org.matrix.msc3381.poll.end`).
    pub async fn polls(&self) -> Vec<MatrixPoll> {
        self.shared.read().await.polls.values().cloned().collect()
    }

    pub async fn end_poll(&self, poll_id: &str) -> Result<()> {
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
        self.http
            .put(format!(
                "{hs}/_matrix/client/v3/rooms/{}/send/org.matrix.msc3381.poll.end/{txn}",
                percent_encode(&room_id)
            ))
            .bearer_auth(&token)
            .json(&json!({
                "m.relates_to": {
                    "rel_type": "m.reference",
                    "event_id": poll_id,
                },
                "org.matrix.msc3381.poll.end": {},
                "org.matrix.msc1767.text": "Poll closed.",
            }))
            .send()
            .await?
            .error_for_status()?;
        let updated = {
            let mut s = self.shared.write().await;
            if let Some(poll) = s.polls.get_mut(poll_id) {
                poll.ended = true;
                Some(poll.clone())
            } else {
                None
            }
        };
        if let Some(p) = updated {
            let _ = self.events_tx.send(MatrixEvent::PollUpdated(Some(p)));
        }
        Ok(())
    }

    /// Removes (kicks) a user from the Matrix room (requires room moderator power level).
    pub async fn kick_participant(&self, user_id: &str, reason: &str) -> Result<()> {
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
        self.http
            .post(format!(
                "{hs}/_matrix/client/v3/rooms/{}/kick",
                percent_encode(&room_id)
            ))
            .bearer_auth(&token)
            .json(&json!({
                "user_id": user_id,
                "reason": reason,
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
        s.polls.clear();
        s.poll_voters.clear();
        s.typing_users.clear();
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
        if let Some(leave_obj) = body
            .pointer("/rooms/leave")
            .and_then(Value::as_object)
            .and_then(|m| m.get(&target_room))
        {
            let timeline_ev = leave_obj
                .pointer("/timeline/events")
                .and_then(Value::as_array);
            let state_ev = leave_obj.pointer("/state/events").and_then(Value::as_array);
            let self_member = timeline_ev
                .into_iter()
                .flatten()
                .rev()
                .chain(state_ev.into_iter().flatten().rev())
                .find(|ev| {
                    ev.get("type").and_then(Value::as_str) == Some("m.room.member")
                        && ev.get("state_key").and_then(Value::as_str) == Some(my_uid.as_str())
                        && matches!(
                            ev.pointer("/content/membership").and_then(Value::as_str),
                            Some("leave" | "ban")
                        )
                });
            {
                let mut s = shared.write().await;
                s.room_id.clear();
            }
            if let Some(ev) = self_member {
                let membership = ev
                    .pointer("/content/membership")
                    .and_then(Value::as_str)
                    .unwrap_or("leave");
                let sender = ev
                    .get("sender")
                    .and_then(Value::as_str)
                    .unwrap_or("moderator");
                let reason_suffix = ev
                    .pointer("/content/reason")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|r| !r.is_empty())
                    .map(|r| format!(": {r}"))
                    .unwrap_or_default();
                if membership == "ban" {
                    let _ = events_tx.send(MatrixEvent::StateChanged(MatrixState::Failed(
                        format!("Banned from Matrix room by {sender}{reason_suffix}"),
                    )));
                } else if sender != my_uid {
                    let _ = events_tx.send(MatrixEvent::StateChanged(MatrixState::Failed(
                        format!("Removed from Matrix room by {sender}{reason_suffix}"),
                    )));
                } else {
                    let _ = events_tx.send(MatrixEvent::StateChanged(MatrixState::Left));
                }
            } else {
                let _ = events_tx.send(MatrixEvent::StateChanged(MatrixState::Failed(
                    "Removed from Matrix room".into(),
                )));
            }
            return Err(MatrixError::NotConnected);
        }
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
    let ephemeral_events = room_obj
        .pointer("/ephemeral/events")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    // Process ephemeral typing notifications (`m.typing`)
    for ev in &ephemeral_events {
        if ev.get("type").and_then(Value::as_str) == Some("m.typing")
            && let Some(arr) = ev.pointer("/content/user_ids").and_then(Value::as_array)
        {
            let current: std::collections::HashSet<String> = arr
                .iter()
                .filter_map(Value::as_str)
                .filter(|u| *u != my_uid)
                .map(str::to_string)
                .collect();
            let mut started: Vec<String> = Vec::new();
            let mut stopped: Vec<String> = Vec::new();
            {
                let mut s = shared.write().await;
                let prev = std::mem::replace(&mut s.typing_users, current.clone());
                for u in current.difference(&prev) {
                    let name = s
                        .participants
                        .get(u)
                        .map(|p| p.display_name.clone())
                        .unwrap_or_else(|| u.clone());
                    started.push(name);
                }
                for u in prev.difference(&current) {
                    let name = s
                        .participants
                        .get(u)
                        .map(|p| p.display_name.clone())
                        .unwrap_or_else(|| u.clone());
                    stopped.push(name);
                }
            }
            for participant_name in started {
                let _ = events_tx.send(MatrixEvent::TypingStatus {
                    participant_name,
                    is_typing: true,
                });
            }
            for participant_name in stopped {
                let _ = events_tx.send(MatrixEvent::TypingStatus {
                    participant_name,
                    is_typing: false,
                });
            }
        }
    }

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
                    let (in_rtc, hand) = s
                        .participants
                        .get(uid)
                        .map(|p| (p.in_rtc_call, p.hand_raised))
                        .unwrap_or((false, false));
                    let p = MatrixParticipant {
                        user_id: uid.to_string(),
                        display_name: dname,
                        in_rtc_call: in_rtc,
                        hand_raised: hand,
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
                            hand_raised: false,
                        });
                entry.in_rtc_call = active;
                let p = entry.clone();
                drop(s);
                let _ = events_tx.send(MatrixEvent::ParticipantUpdated(p));
            }
            "org.matrix.msc4143.raise_hand" | "m.call.raise_hand" => {
                let uid = ev
                    .get("state_key")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(sender);
                if uid.is_empty() || uid == my_uid {
                    continue;
                }
                let raised = ev
                    .pointer("/content/raised")
                    .and_then(Value::as_bool)
                    .unwrap_or_else(|| ev.pointer("/content/timestamp").is_some());
                let mut s = shared.write().await;
                let entry =
                    s.participants
                        .entry(uid.to_string())
                        .or_insert_with(|| MatrixParticipant {
                            user_id: uid.to_string(),
                            display_name: uid.to_string(),
                            in_rtc_call: true,
                            hand_raised: raised,
                        });
                entry.hand_raised = raised;
                let p = entry.clone();
                drop(s);
                let _ = events_tx.send(MatrixEvent::ParticipantUpdated(p));
            }
            "m.poll.start" | "org.matrix.msc3381.poll.start" => {
                if let Some(content) = ev.get("content")
                    && !ev_id.is_empty()
                    && let Some(poll) = parse_matrix_poll_start(&ev_id, content)
                {
                    let mut s = shared.write().await;
                    if let std::collections::hash_map::Entry::Vacant(e) = s.polls.entry(ev_id) {
                        e.insert(poll.clone());
                        drop(s);
                        let _ = events_tx.send(MatrixEvent::PollUpdated(Some(poll)));
                    }
                }
            }
            "m.poll.response" | "org.matrix.msc3381.poll.response" => {
                let poll_id = ev
                    .pointer("/content/m.relates_to/event_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let answers: Vec<String> = ev
                    .pointer("/content/org.matrix.msc3381.poll.response/answers")
                    .or_else(|| ev.pointer("/content/m.poll.response/answers"))
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                if !poll_id.is_empty() && !sender.is_empty() {
                    let updated = {
                        let mut guard = shared.write().await;
                        let s = &mut *guard;
                        let voters = s.poll_voters.entry(poll_id.to_string()).or_default();
                        if let Some(poll) = s.polls.get_mut(poll_id) {
                            apply_matrix_poll_response(poll, voters, sender, &answers);
                            Some(poll.clone())
                        } else {
                            None
                        }
                    };
                    if let Some(p) = updated {
                        let _ = events_tx.send(MatrixEvent::PollUpdated(Some(p)));
                    }
                }
            }
            "m.poll.end" | "org.matrix.msc3381.poll.end" => {
                let poll_id = ev
                    .pointer("/content/m.relates_to/event_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !poll_id.is_empty() {
                    let updated = {
                        let mut s = shared.write().await;
                        if let Some(poll) = s.polls.get_mut(poll_id) {
                            poll.ended = true;
                            Some(poll.clone())
                        } else {
                            None
                        }
                    };
                    if let Some(p) = updated {
                        let _ = events_tx.send(MatrixEvent::PollUpdated(Some(p)));
                    }
                }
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
                        if sender == my_uid && !s.display_name.trim().is_empty() {
                            s.display_name.clone()
                        } else {
                            s.participants
                                .get(sender)
                                .map(|p| p.display_name.clone())
                                .unwrap_or_else(|| sender.to_string())
                        }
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

/// Parses an MSC3381 `m.poll.start` / `org.matrix.msc3381.poll.start` event content.
pub fn parse_matrix_poll_start(event_id: &str, content: &Value) -> Option<MatrixPoll> {
    let start = content
        .get("org.matrix.msc3381.poll.start")
        .or_else(|| content.get("m.poll.start"))?;
    let question = start
        .pointer("/question/org.matrix.msc1767.text")
        .or_else(|| start.pointer("/question/m.text"))
        .or_else(|| start.pointer("/question/body"))
        .and_then(Value::as_str)?
        .trim()
        .to_string();
    let answers = start.get("answers").and_then(Value::as_array)?;
    let options: Vec<MatrixPollOption> = answers
        .iter()
        .enumerate()
        .filter_map(|(idx, a)| {
            let answer_id = a.get("id").and_then(Value::as_str)?.to_string();
            let label = a
                .get("org.matrix.msc1767.text")
                .or_else(|| a.get("m.text"))
                .or_else(|| a.get("body"))
                .and_then(Value::as_str)?
                .trim()
                .to_string();
            Some(MatrixPollOption {
                index: idx as u32,
                answer_id,
                label,
                votes: 0,
            })
        })
        .collect();
    if question.is_empty() || options.is_empty() {
        return None;
    }
    Some(MatrixPoll {
        id: event_id.to_string(),
        question,
        options,
        ended: false,
    })
}

/// Applies a voter's latest MSC3381 `poll.response` selection and recomputes tallies.
pub fn apply_matrix_poll_response(
    poll: &mut MatrixPoll,
    voters: &mut HashMap<String, Vec<String>>,
    voter_id: &str,
    answer_ids: &[String],
) {
    if poll.ended {
        return;
    }
    voters.insert(voter_id.to_string(), answer_ids.to_vec());
    for opt in &mut poll.options {
        opt.votes = voters
            .values()
            .filter(|chosen| chosen.iter().any(|id| id == &opt.answer_id))
            .count() as u32;
    }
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

    #[test]
    fn parses_matrix_msc3381_poll_start_and_tallies_votes() {
        let start = json!({
            "org.matrix.msc3381.poll.start": {
                "question": { "org.matrix.msc1767.text": "Preferred codec?" },
                "answers": [
                    { "id": "a0", "org.matrix.msc1767.text": "AV1" },
                    { "id": "a1", "org.matrix.msc1767.text": "VP9" }
                ]
            }
        });
        let mut poll = parse_matrix_poll_start("$poll1", &start).expect("poll start");
        assert_eq!(poll.question, "Preferred codec?");
        assert_eq!(poll.options.len(), 2);

        let mut voters = HashMap::new();
        apply_matrix_poll_response(&mut poll, &mut voters, "@alice:local", &["a0".into()]);
        apply_matrix_poll_response(&mut poll, &mut voters, "@bob:local", &["a1".into()]);
        assert_eq!(poll.options[0].votes, 1);
        assert_eq!(poll.options[1].votes, 1);

        // Latest response per voter replaces earlier vote per MSC3381
        apply_matrix_poll_response(&mut poll, &mut voters, "@bob:local", &["a0".into()]);
        assert_eq!(poll.options[0].votes, 2);
        assert_eq!(poll.options[1].votes, 0);
    }

    #[tokio::test]
    async fn matrix_sync_room_leave_kick_emits_terminal_state_and_stops_polling() {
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
                        let hit = hits.fetch_add(1, Ordering::Relaxed);
                        if hit == 0 {
                            r#"{"next_batch":"s1","rooms":{"join":{"!r1:local":{"state":{"events":[]},"timeline":{"events":[]}}}}}"#.to_string()
                        } else {
                            r#"{"next_batch":"s2","rooms":{"leave":{"!r1:local":{"timeline":{"events":[{"type":"m.room.member","state_key":"@u:local","sender":"@mod:local","content":{"membership":"leave","reason":"Removed by moderator"}}]}}}}} "#.trim().to_string()
                        }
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
        let mut events = client.subscribe();
        let url = format!("http://127.0.0.1:{port}/room/kick-test");
        client
            .join(&url, "KickVictim")
            .await
            .expect("join mock matrix");

        let mut terminal_err: Option<String> = None;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline && terminal_err.is_none() {
            if let Ok(Ok(MatrixEvent::StateChanged(MatrixState::Failed(reason)))) =
                tokio::time::timeout(std::time::Duration::from_millis(120), events.recv()).await
            {
                terminal_err = Some(reason);
            }
        }
        assert!(
            terminal_err
                .as_deref()
                .is_some_and(|r| r.contains("Removed by moderator")),
            "R7.4: Matrix /sync /rooms/leave kick must emit MatrixState::Failed with reason (got {terminal_err:?})"
        );

        // Sync task must stop polling after room removal
        let hits_after = sync_hits.load(Ordering::Relaxed);
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert_eq!(
            sync_hits.load(Ordering::Relaxed),
            hits_after,
            "R7.4: Matrix /sync task must stop polling after user is removed from room"
        );
        server.abort();
    }

    #[tokio::test]
    async fn matrix_self_reaction_uses_display_name_instead_of_mxid() {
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
                        let hit = hits.fetch_add(1, Ordering::Relaxed);
                        if hit == 0 {
                            r#"{"next_batch":"s1","rooms":{"join":{"!r1:local":{"state":{"events":[]},"timeline":{"events":[]}}}}}"#.to_string()
                        } else if hit == 1 {
                            r#"{"next_batch":"s2","rooms":{"join":{"!r1:local":{"timeline":{"events":[{"type":"m.reaction","event_id":"$react1","sender":"@u:local","content":{"m.relates_to":{"rel_type":"m.annotation","event_id":"$m1","key":"👍"}}}]}}}}}"#.to_string()
                        } else {
                            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                            r#"{"next_batch":"s3","rooms":{"join":{}}}"#.to_string()
                        }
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
        let mut events = client.subscribe();
        let url = format!("http://127.0.0.1:{port}/room/react-test");
        client.join(&url, "Alice").await.expect("join mock matrix");

        let mut reaction_sender: Option<String> = None;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline && reaction_sender.is_none() {
            if let Ok(Ok(MatrixEvent::ReactionReceived { sender_name, .. })) =
                tokio::time::timeout(std::time::Duration::from_millis(120), events.recv()).await
            {
                reaction_sender = Some(sender_name);
            }
        }
        assert_eq!(
            reaction_sender.as_deref(),
            Some("Alice"),
            "R14.3: Matrix self-reaction must use display name 'Alice', not raw MXID"
        );
        let _ = client.leave().await;
        server.abort();
    }

    #[tokio::test]
    async fn matrix_poll_start_echo_preserves_votes_and_ended_state() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let echo_ready = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let echo_flag = Arc::clone(&echo_ready);
        let sync_hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&sync_hits);
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let hits = Arc::clone(&hits_bg);
                let flag = Arc::clone(&echo_flag);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let body = if first_line.contains("/_matrix/client/v3/sync") {
                        let hit = hits.fetch_add(1, Ordering::Relaxed);
                        if hit == 0 {
                            r#"{"next_batch":"s1","rooms":{"join":{"!r1:local":{"state":{"events":[]},"timeline":{"events":[]}}}}}"#.to_string()
                        } else if flag.swap(false, Ordering::SeqCst) {
                            r#"{"next_batch":"s2","rooms":{"join":{"!r1:local":{"timeline":{"events":[{"type":"org.matrix.msc3381.poll.start","event_id":"$poll1","sender":"@u:local","content":{"org.matrix.msc3381.poll.start":{"question":{"org.matrix.msc1767.text":"Lunch?"},"answers":[{"id":"a0","org.matrix.msc1767.text":"Pizza"},{"id":"a1","org.matrix.msc1767.text":"Sushi"}]}}}]}}}}}"#.to_string()
                        } else {
                            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
                            r#"{"next_batch":"s3","rooms":{"join":{}}}"#.to_string()
                        }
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
                    } else if first_line.contains("poll.start") {
                        r#"{"event_id":"$poll1"}"#.to_string()
                    } else {
                        r#"{"event_id":"$ev2"}"#.to_string()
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
        let url = format!("http://127.0.0.1:{port}/room/poll-echo");
        client.join(&url, "Alice").await.expect("join mock matrix");

        let poll_id = client
            .create_poll("Lunch?", &["Pizza".into(), "Sushi".into()])
            .await
            .expect("create_poll");
        client.vote_poll(&poll_id, &[0]).await.expect("vote_poll");
        client.end_poll(&poll_id).await.expect("end_poll");

        // Trigger the delayed /sync echo of `$poll1`'s `poll.start` event
        echo_ready.store(true, Ordering::SeqCst);
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;

        let current = client
            .shared
            .read()
            .await
            .polls
            .get(&poll_id)
            .cloned()
            .expect("poll present");
        assert_eq!(
            current.options[0].votes, 1,
            "R15.2: Matrix /sync echo of poll.start must not wipe cast votes (poll={current:?})"
        );
        assert!(
            current.ended,
            "R15.2: Matrix /sync echo of poll.start must not resurrect an ended poll"
        );

        let _ = client.leave().await;
        server.abort();
    }
}
