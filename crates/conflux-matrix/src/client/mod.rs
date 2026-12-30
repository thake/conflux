//! Pure-Rust Matrix Client-Server API v3 + MSC4143 / MSC3401 MatrixRTC (Element Call) client.
//!
//! Handles `.well-known/matrix/client` discovery (`org.matrix.msc4143.rtc_foci`), user/guest
//! authentication, room creation/joining, `org.matrix.msc3401.call.member` RTC state events,
//! OpenID token exchange with `lk-jwt-service` (`POST /sfu/get`) for LiveKit SFU credentials,
//! and `/_matrix/client/v3/sync` long-polling for roster, timeline chat, and `m.reaction` events.

use crate::error::{MatrixError, Result};
use crate::url::MatrixCallUrl;
use jiff::Timestamp;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{Mutex, RwLock, broadcast};
use tracing::{debug, info, warn};
use uuid::Uuid;

mod actions;
mod sync;
#[cfg(test)]
mod tests;

pub use actions::{apply_matrix_poll_response, parse_matrix_poll_start};
use sync::{percent_encode, sync_once_inner};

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
    pub timestamp: Timestamp,
    pub is_self: bool,
}

#[derive(Debug, Clone)]
pub enum MatrixEvent {
    StateChanged(MatrixState),
    SelfUserId(String),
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

#[derive(Clone, Deserialize)]
pub struct LiveKitSfuGrant {
    pub url: String,
    pub jwt: String,
}

impl std::fmt::Debug for LiveKitSfuGrant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveKitSfuGrant")
            .field("url", &conflux_common::redact_url_query(&self.url))
            .field("jwt", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct OpenIdToken {
    access_token: String,
    expires_in: u64,
    matrix_server_name: String,
    token_type: String,
}

impl std::fmt::Debug for OpenIdToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenIdToken")
            .field("access_token", &"[REDACTED]")
            .field("expires_in", &self.expires_in)
            .field("matrix_server_name", &self.matrix_server_name)
            .field("token_type", &self.token_type)
            .finish()
    }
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

use conflux_common::{BROWSER_ACCEPT_LANGUAGE, BROWSER_USER_AGENT, derive_http_origin};

static TXN_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn next_txn_id() -> String {
    let ms = Timestamp::now().as_millisecond().max(0);
    let seq = TXN_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("m{ms}.{seq}")
}

fn generate_guest_username() -> String {
    const COLORS: &[&str] = &[
        "amber", "azure", "cedar", "cobalt", "coral", "crimson", "emerald", "golden", "indigo",
        "ivory", "jade", "ochre", "olive", "russet", "saffron", "silver", "slate", "teal",
    ];
    const ADJS: &[&str] = &[
        "bright", "brisk", "calm", "clever", "crisp", "eager", "gentle", "keen", "lively",
        "nimble", "quiet", "rapid", "steady", "swift", "vivid", "warm",
    ];
    const ANIMALS: &[&str] = &[
        "badger", "crane", "dolphin", "falcon", "ferret", "finch", "fox", "heron", "lynx",
        "marten", "osprey", "otter", "plover", "puffin", "robin", "sparrow",
    ];
    let bytes = *Uuid::new_v4().as_bytes();
    let c = COLORS[(bytes[0] as usize) % COLORS.len()];
    let a = ADJS[(bytes[1] as usize) % ADJS.len()];
    let n = ANIMALS[(bytes[2] as usize) % ANIMALS.len()];
    format!("{c}-{a}-{n}")
}

fn generate_device_id() -> String {
    let bytes = *Uuid::new_v4().as_bytes();
    bytes[..10]
        .iter()
        .map(|b| (b'A' + (b % 26)) as char)
        .collect()
}

impl MatrixClient {
    pub fn new() -> Result<Self> {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::ACCEPT_LANGUAGE,
            reqwest::header::HeaderValue::from_static(BROWSER_ACCEPT_LANGUAGE),
        );
        let redirect_policy = reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 10 {
                return attempt.error("too many redirects");
            }
            if let Some(prev) = attempt.previous().last() {
                if prev.scheme() == "https" && attempt.url().scheme() != "https" {
                    return attempt.error("refusing https -> http redirect downgrade");
                }
                let prev_path = prev.path().to_ascii_lowercase();
                let is_auth_path =
                    prev_path.starts_with("/_matrix/") || prev_path.starts_with("/sfu/");
                if is_auth_path && prev.origin() != attempt.url().origin() {
                    return attempt
                        .error("refusing cross-origin redirect on authenticated Matrix endpoint");
                }
            }
            attempt.follow()
        });
        let http = Client::builder()
            .user_agent(BROWSER_USER_AGENT)
            .default_headers(headers)
            .referer(false)
            .redirect(redirect_policy)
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
                let candidate = base.trim_end_matches('/');
                if let Ok(mut u) = conflux_common::validate_derived_endpoint_url(
                    &parsed.homeserver_url,
                    candidate,
                    false,
                ) {
                    let _ = u.set_username("");
                    let _ = u.set_password(None);
                    u.set_query(None);
                    u.set_fragment(None);
                    hs_url = u.as_str().trim_end_matches('/').to_string();
                } else {
                    warn!(
                        url = %crate::url::redact_url_for_error(candidate),
                        "Ignoring unsafe Matrix .well-known homeserver base_url"
                    );
                }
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
                        let candidate = u.trim_end_matches('/');
                        if let Ok(mut lk_u) = conflux_common::validate_derived_endpoint_url(
                            &parsed.homeserver_url,
                            candidate,
                            false,
                        ) {
                            let _ = lk_u.set_username("");
                            let _ = lk_u.set_password(None);
                            lk_u.set_query(None);
                            lk_u.set_fragment(None);
                            lk_svc_url = Some(lk_u.as_str().trim_end_matches('/').to_string());
                            break;
                        }
                        warn!(
                            url = %crate::url::redact_url_for_error(candidate),
                            "Ignoring unsafe Matrix .well-known livekit_service_url"
                        );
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
        // Validate homeserver endpoint security BEFORE sending any Bearer token (/whoami, /profile, /join).
        conflux_common::validate_derived_endpoint_url(&parsed.homeserver_url, &hs, false).map_err(
            |e| MatrixError::Auth(format!("Refusing unsafe Matrix homeserver URL: {e}")),
        )?;
        let name_clean = if display_name.trim().is_empty() {
            "Guest".to_string()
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
                .map_err(|e| MatrixError::Auth(format!("whoami failed: {}", e.without_url())))?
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
                .unwrap_or_else(generate_device_id);
            (tok, uid, did)
        } else {
            self.register_ephemeral_user(&hs).await?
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

        let lk_svc = cfg.livekit_service_url.clone().ok_or_else(|| {
            MatrixError::Protocol(
                "Homeserver .well-known/matrix/client does not advertise org.matrix.msc4143.rtc_foci (livekit)"
                    .into(),
            )
        })?;

        // Validate LiveKit JWT service endpoint before transmitting Matrix OpenID credentials
        conflux_common::validate_derived_endpoint_url(&parsed.homeserver_url, &lk_svc, false)
            .map_err(|e| {
                MatrixError::Auth(format!(
                    "Refusing unsafe Matrix LiveKit JWT service URL: {e}"
                ))
            })?;

        // Populate room/auth state so initial /sync can populate room members and active foci
        // before requesting LiveKit SFU JWT (matching Element Call join ordering).
        {
            let mut s = self.shared.write().await;
            s.homeserver_url = hs.clone();
            s.access_token = access_token.clone();
            s.user_id = user_id.clone();
            s.device_id = device_id.clone();
            s.display_name = name_clean.clone();
            s.room_id = room_id.clone();
            s.last_event_id = None;
            s.livekit_grant = None;
            s.participants.clear();
            s.polls.clear();
            s.poll_voters.clear();
            s.typing_users.clear();
        }
        if !user_id.is_empty() {
            let _ = self
                .events_tx
                .send(MatrixEvent::SelfUserId(user_id.clone()));
        }

        // 3. Initial /sync + best-effort MSC4143 /_matrix/client/v1/rtc/transports discovery
        let initial_since = sync_once_inner(&self.http, &self.events_tx, &self.shared, None, 0)
            .await
            .unwrap_or(None);
        let _ = self
            .http
            .get(format!("{hs}/_matrix/client/v1/rtc/transports"))
            .bearer_auth(&access_token)
            .send()
            .await;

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
            .map_err(|e| {
                MatrixError::Auth(format!("OpenID token request failed: {}", e.without_url()))
            })?
            .json()
            .await?;

        let mut sfu_req = self.http.post(format!("{lk_svc}/sfu/get")).json(&json!({
            "room": room_id,
            "openid_token": openid,
            "device_id": device_id,
        }));
        if let Some(origin) = derive_http_origin(&hs) {
            sfu_req = sfu_req.header(reqwest::header::ORIGIN, origin);
        }
        let sfu_resp = sfu_req.send().await?;
        if !sfu_resp.status().is_success() {
            let st = sfu_resp.status();
            let body = sfu_resp.text().await.unwrap_or_default();
            return Err(MatrixError::Auth(format!(
                "lk-jwt-service /sfu/get failed ({st}): {body}"
            )));
        }
        let grant: LiveKitSfuGrant = sfu_resp.json().await?;
        conflux_common::validate_derived_endpoint_url(&parsed.homeserver_url, &grant.url, true)
            .map_err(|e| {
                MatrixError::Auth(format!(
                    "Refusing unsafe LiveKit SFU URL from lk-jwt-service: {e}"
                ))
            })?;
        info!(sfu_url = %crate::url::redact_url_for_error(&grant.url), %room_id, "Obtained MatrixRTC LiveKit SFU JWT from lk-jwt-service");

        // 5. Publish MSC3401/MSC4143 MatrixRTC `org.matrix.msc3401.call.member` state event
        //    matching Element Call (`membershipID` + `focus_selection: "multi_sfu"`).
        let state_key = format!("_{user_id}_{device_id}_m.call");
        let call_member_body = json!({
            "application": "m.call",
            "call_id": "",
            "scope": "m.room",
            "device_id": device_id,
            "membershipID": format!("{user_id}:{device_id}"),
            "expires": 14_400_000,
            "focus_active": {
                "type": "livekit",
                "focus_selection": "multi_sfu"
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

        {
            let mut s = self.shared.write().await;
            s.last_event_id = last_event_id;
            s.livekit_grant = Some(grant.clone());
        }

        let _ = self
            .events_tx
            .send(MatrixEvent::StateChanged(MatrixState::Connected));

        // 6. Spawn /sync long-poll loop (30 s timeout matching matrix-js-sdk).
        //    Pass only `(http, events_tx, shared)` (NOT `self`) so there is NO `Arc` cycle back to `sync_task`.
        let http_bg = self.http.clone();
        let events_bg = self.events_tx.clone();
        let shared_bg = Arc::clone(&self.shared);
        let sync_handle = tokio::spawn(async move {
            let mut since = initial_since;
            let mut backoff_ms: u64 = 600;
            loop {
                match sync_once_inner(&http_bg, &events_bg, &shared_bg, since.as_deref(), 30_000)
                    .await
                {
                    Ok(next) => {
                        backoff_ms = 600;
                        if next.is_some() {
                            since = next;
                        }
                    }
                    Err(MatrixError::NotConnected) => break,
                    Err(MatrixError::Http {
                        status: Some(401 | 403),
                        message,
                    }) => {
                        let msg = format!("Matrix /sync authentication failed: {message}");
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

    async fn register_ephemeral_user(&self, hs: &str) -> Result<(String, String, String)> {
        let username = generate_guest_username();
        let password = Uuid::new_v4().simple().to_string();
        let resp = self
            .http
            .post(format!("{hs}/_matrix/client/v3/register"))
            .json(&json!({
                "username": username,
                "password": password,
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
                .map(str::to_string)
                .unwrap_or_else(generate_device_id);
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
            .map(str::to_string)
            .unwrap_or_else(generate_device_id);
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

        // Bare slug: resolve alias via `/directory/room/` first (matching Element Call),
        // then join by room ID with `?server_name=...&via=...`, falling back to direct alias join/create.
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

        if let Ok(dir_resp) = self
            .http
            .get(format!(
                "{hs}/_matrix/client/v3/directory/room/{}",
                percent_encode(&alias)
            ))
            .bearer_auth(token)
            .send()
            .await
            && dir_resp.status().is_success()
            && let Ok(v) = dir_resp.json::<Value>().await
            && let Some(resolved_id) = v.get("room_id").and_then(Value::as_str)
        {
            let enc_srv = percent_encode(server_name);
            let join_resp = self
                .http
                .post(format!(
                    "{hs}/_matrix/client/v3/join/{}?server_name={enc_srv}&via={enc_srv}",
                    percent_encode(resolved_id)
                ))
                .bearer_auth(token)
                .json(&json!({}))
                .send()
                .await?;
            if join_resp.status().is_success() {
                let jv: Value = join_resp.json().await?;
                if let Some(id) = jv.get("room_id").and_then(Value::as_str) {
                    return Ok(id.to_string());
                }
            }
        }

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
            // Clear our MSC3401 MatrixRTC membership state event and drain response bodies
            // so Synapse never logs premature client disconnects (`0B 200!`).
            let state_key = format!("_{uid}_{did}_m.call");
            if let Ok(r) = self
                .http
                .put(format!(
                    "{hs}/_matrix/client/v3/rooms/{}/state/org.matrix.msc3401.call.member/{}",
                    percent_encode(&room_id),
                    percent_encode(&state_key)
                ))
                .bearer_auth(&token)
                .json(&json!({}))
                .send()
                .await
            {
                let _ = r.bytes().await;
            }
            if let Ok(r) = self
                .http
                .post(format!(
                    "{hs}/_matrix/client/v3/rooms/{}/leave",
                    percent_encode(&room_id)
                ))
                .bearer_auth(&token)
                .json(&json!({}))
                .send()
                .await
            {
                let _ = r.bytes().await;
            }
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
