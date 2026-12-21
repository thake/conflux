pub mod demo_bot;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse};
use axum::routing::{delete, get, post};
use axum::{Form, Json, Router};
use conflux_sfb::media_negotiation::{
    MediaNegotiationRequest, MediaNegotiationResponse, TurnCredentials,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{Notify, RwLock};
use tracing::info;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct MockServerConfig {
    pub lobby_admit_delay: Duration,
    pub server_fqdn: String,
    /// Optional `data:application/sdp;...` URI delivered as `mediaAnswer` when a client invokes
    /// `addApplicationSharing` (enables full local RDP-over-ICE-TCP E2E testing).
    pub appsharing_answer_href: Option<String>,
    /// When `true`, organizer denies lobby entry (`onlineMeetingInvitation` `"Failed"`).
    pub deny_lobby: bool,
    /// When `true` and only a single participant is in the room, the mock host replies to chat
    /// messages with a realistic typing indicator + echo reply.
    pub auto_reply_bot: bool,
}

impl Default for MockServerConfig {
    fn default() -> Self {
        Self {
            lobby_admit_delay: Duration::from_millis(1200),
            server_fqdn: "mock-sfb2019.local".into(),
            appsharing_answer_href: None,
            deny_lobby: false,
            auto_reply_bot: true,
        }
    }
}

#[derive(Default)]
struct SessionRecord {
    display_name: String,
    meeting_uri: String,
    events: Vec<Value>,
    notify: Arc<Notify>,
    av_offer_href: Option<String>,
}

struct AppState {
    base_url: String,
    config: MockServerConfig,
    sessions: RwLock<HashMap<String, SessionRecord>>,
    appsharing_offer_sdp: RwLock<Option<String>>,
    appsharing_offer_notify: Arc<Notify>,
}

#[derive(Deserialize)]
struct EventsQuery {
    #[serde(default)]
    ack: usize,
}

#[derive(Deserialize)]
struct OAuthTokenForm {
    grant_type: String,
    ms_rtc_conferenceuri: String,
    #[serde(default)]
    password: Option<String>,
}

#[derive(Deserialize)]
struct CreateAppRequest {
    #[serde(rename = "DisplayName", default)]
    display_name: Option<String>,
}

#[derive(Deserialize)]
struct JoinMeetingBody {
    #[serde(rename = "onlineMeetingUri")]
    online_meeting_uri: String,
}

pub struct RunningMockServer {
    pub addr: SocketAddr,
    pub base_url: String,
    state: Arc<AppState>,
    handle: tokio::task::JoinHandle<()>,
}

impl RunningMockServer {
    pub fn sample_meeting_url(&self) -> String {
        format!("{}/alice.organizer/MOCK1234", self.base_url)
    }

    /// Waits for a client to POST an `applicationSharing` SDP offer and returns its decoded SDP.
    pub async fn wait_appsharing_offer_sdp(&self, timeout: Duration) -> Option<String> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if let Some(sdp) = self.state.appsharing_offer_sdp.read().await.clone() {
                return Some(sdp);
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return None;
            }
            let _ = tokio::time::timeout(remaining, self.state.appsharing_offer_notify.notified())
                .await;
        }
    }

    pub fn shutdown(self) {
        self.handle.abort();
    }
}

/// Starts a faithful Skype for Business Server 2019 mock implementing:
/// - `sb-data-*` Join Launcher HTML
/// - `401 WWW-Authenticate: MsRtcOAuth` discovery
/// - `/WebTicket/oauthtoken` (`grant_type=urn:microsoft.rtc:anonmeeting`)
/// - UCWA 2.0 HAL+JSON applications, `joinOnlineMeeting`, `sender[].events[]`, and `sendMessage`
pub async fn start_mock_server(
    bind_addr: SocketAddr,
    config: MockServerConfig,
) -> std::io::Result<RunningMockServer> {
    let listener = TcpListener::bind(bind_addr).await?;
    let addr = listener.local_addr()?;
    let base_url = format!("http://{addr}");

    let state = Arc::new(AppState {
        base_url: base_url.clone(),
        config,
        sessions: RwLock::new(HashMap::new()),
        appsharing_offer_sdp: RwLock::new(None),
        appsharing_offer_notify: Arc::new(Notify::new()),
    });

    let app = build_router(Arc::clone(&state));
    let handle = tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            tracing::error!(error = %e, "mock server exited with error");
        }
    });

    Ok(RunningMockServer {
        addr,
        base_url,
        state,
        handle,
    })
}

fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/{organizer}/", get(join_launcher_missing_id))
        .route("/{organizer}/{meeting_id}", get(join_launcher_valid))
        .route("/WebTicket/oauthtoken", post(issue_anonymous_token))
        .route(
            "/ucwa/oauth/v1/applications",
            get(ucwa_unauth_challenge).post(create_ucwa_application),
        )
        .route(
            "/ucwa/oauth/v1/applications/{sid}",
            delete(delete_application),
        )
        .route("/ucwa/oauth/v1/applications/{sid}/events", get(poll_events))
        .route(
            "/ucwa/oauth/v1/applications/{sid}/communication/joinOnlineMeeting",
            post(join_online_meeting),
        )
        .route(
            "/ucwa/oauth/v1/applications/{sid}/communication/messaging/sendMessage",
            post(post_chat_plain),
        )
        .route(
            "/ucwa/oauth/v1/applications/{sid}/communication/messaging/setIsTyping",
            post(post_set_is_typing),
        )
        .route(
            "/ucwa/oauth/v1/applications/{sid}/communication/media",
            post(post_media),
        )
        .route(
            "/ucwa/oauth/v1/applications/{sid}/communication/audioVideoInvitations",
            post(post_audio_video_invitation),
        )
        .route(
            "/ucwa/oauth/v1/applications/{sid}/communication/audioVideoSession",
            get(get_audio_video_session),
        )
        .route(
            "/ucwa/oauth/v1/applications/{sid}/communication/audioVideoSession/renegotiations",
            post(post_audio_video_renegotiation),
        )
        .route(
            "/ucwa/oauth/v1/applications/{sid}/communication/applicationSharingInvitations",
            post(post_application_sharing_invitation),
        )
        .route(
            "/ucwa/oauth/v1/applications/{sid}/communication/applicationSharingSession/renegotiations",
            post(post_application_sharing_renegotiation),
        )
        .route(
            "/ucwa/oauth/v1/applications/{sid}/communication/mediaRelayAccessToken",
            get(get_media_relay_token),
        )
        .route(
            "/ucwa/oauth/v1/applications/{sid}/mediaPolicies",
            get(get_media_policies),
        )
        .with_state(state)
}

/// Sanitizes untrusted URL path segments before embedding them in mock HTML/JS responses.
fn sanitize_mock_path_segment(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '@'))
        .collect()
}

async fn join_launcher_missing_id(
    State(state): State<Arc<AppState>>,
    Path(organizer): Path<String>,
) -> impl IntoResponse {
    let safe_organizer = sanitize_mock_path_segment(&organizer);
    let html = format!(
        r#"<html xmlns="http://www.w3.org/1999/xhtml" class="reachJoinHtml">
<head><title>Skype for Business</title>
<script type="text/javascript">
    var reachURL = "";
    var escapedXML = "";
    var validMeeting = "False";
    var reachClientProductName = "Skype for Business Web App";
    var isLwaEnabled = "False";
    var errorCode = "1";
    var diagInfo = "Machine\x3aMOCK-SFB Error\x3a Meeting URL format may be invalid for {safe_organizer}";
    var resourceUrl = "/Meet/tgt-mock/JavaScriptResourceHandler.ashx?lcs_se_w17_ship7.0.2046.123&language=";
</script></head><body>Invalid meeting link</body></html>"#
    );

    let mut headers = HeaderMap::new();
    headers.insert(
        "x-ms-server-fqdn",
        HeaderValue::from_str(&state.config.server_fqdn).unwrap(),
    );
    headers.insert(
        "x-ms-correlation-id",
        HeaderValue::from_str(&Uuid::new_v4().to_string()).unwrap(),
    );
    (StatusCode::OK, headers, Html(html))
}

async fn join_launcher_valid(
    State(state): State<Arc<AppState>>,
    Path((organizer, meeting_id)): Path<(String, String)>,
) -> impl IntoResponse {
    let organizer = sanitize_mock_path_segment(&organizer);
    let meeting_id = sanitize_mock_path_segment(&meeting_id);
    let conf_uri = format!("sip:{organizer}@mock.local;gruu;opaque=app:conf:focus:id:{meeting_id}");
    let ucwa_public_url = format!("{}/ucwa/oauth/v1/applications", state.base_url);
    let reach_url = format!(
        "{}/lwa/WebPages/LwaClient.aspx?legacy=RmFsc2U!",
        state.base_url
    );
    let escaped_xml = format!(
        "&lt;?xml&#32;version=&quot;1.0&quot;&#32;encoding=&quot;utf-8&quot;?&gt;\
         &lt;conf-info&gt;\
         &lt;conf-uri&gt;{conf_uri}&lt;/conf-uri&gt;\
         &lt;conf-key&gt;{meeting_id}&lt;/conf-key&gt;\
         &lt;ucwa-url&gt;{ucwa_public_url}&lt;/ucwa-url&gt;\
         &lt;ucwa-public-url&#32;xmlns=&quot;http://schemas.microsoft.com/rtc/2016/09/simplejoinconfdoc-extensions&quot;&gt;{ucwa_public_url}&lt;/ucwa-public-url&gt;\
         &lt;/conf-info&gt;"
    );

    let html = format!(
        r#"<!DOCTYPE html>
<html xmlns="http://www.w3.org/1999/xhtml" class="reachJoinHtml"
    sb-data-meetUrl="{base}/{organizer}/{meeting_id}"
    sb-data-escapedXml="{escaped_xml}"
    sb-data-validMeeting="True"
    sb-data-reachUrl="{reach_url}"
    sb-data-errorCode="-1"
    sb-data-isLwaEnabled="True"
    sb-data-isOnPrem="True"
>
<head>
    <title>Skype for Business</title>
    <link rel="Stylesheet" href="/Meet/tgt-mock/Resources/ReachClient.css?lcs_se_w17_ship7.0.2046.123" />
</head>
<body>Skype for Business 2019 Mock Join Launcher</body>
</html>"#,
        base = state.base_url
    );

    let mut headers = HeaderMap::new();
    headers.insert(
        "x-ms-server-fqdn",
        HeaderValue::from_str(&state.config.server_fqdn).unwrap(),
    );
    headers.insert(
        "x-ms-correlation-id",
        HeaderValue::from_str(&Uuid::new_v4().to_string()).unwrap(),
    );
    (StatusCode::OK, headers, Html(html))
}

async fn ucwa_unauth_challenge(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let mut headers = HeaderMap::new();
    let val = format!(
        r#"MsRtcOAuth href="{}/WebTicket/oauthtoken",grant_type="urn:microsoft.rtc:anonmeeting""#,
        state.base_url
    );
    headers.insert("www-authenticate", HeaderValue::from_str(&val).unwrap());
    (StatusCode::UNAUTHORIZED, headers, "Unauthorized")
}

async fn issue_anonymous_token(Form(form): Form<OAuthTokenForm>) -> impl IntoResponse {
    if form.grant_type != "urn:microsoft.rtc:anonmeeting" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "unsupported_grant_type" })),
        )
            .into_response();
    }
    let _ = (&form.ms_rtc_conferenceuri, &form.password);
    (
        StatusCode::OK,
        Json(json!({
            "access_token": format!("anon-{}", Uuid::new_v4()),
            "expires_in": 3600,
            "token_type": "Bearer",
            "ms_rtc_identity": format!("sip:guest-{}@mock.local", Uuid::new_v4()),
        })),
    )
        .into_response()
}

async fn create_ucwa_application(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateAppRequest>,
) -> impl IntoResponse {
    let sid = Uuid::new_v4().to_string();
    let display_name = req.display_name.unwrap_or_else(|| "Linux Guest".into());

    {
        let mut sessions = state.sessions.write().await;
        sessions.insert(
            sid.clone(),
            SessionRecord {
                display_name: display_name.clone(),
                meeting_uri: String::new(),
                events: Vec::new(),
                notify: Arc::new(Notify::new()),
                av_offer_href: None,
            },
        );
    }

    let app_json = json!({
        "culture": "en-US",
        "userAgent": "SkypeForBusinessLinux/0.1.0",
        "_links": {
            "self": { "href": format!("/ucwa/oauth/v1/applications/{sid}") },
            "events": { "href": format!("/ucwa/oauth/v1/applications/{sid}/events?ack=0") }
        },
        "_embedded": {
            "me": {
                "name": display_name,
                "uri": format!("sip:guest-{sid}@mock.local")
            },
            "communication": {
                "videoBasedScreenSharing": "Enabled",
                "_links": {
                    "joinOnlineMeeting": {
                        "href": format!("/ucwa/oauth/v1/applications/{sid}/communication/joinOnlineMeeting")
                    },
                    "mediaRelayAccessToken": {
                        "href": format!("/ucwa/oauth/v1/applications/{sid}/communication/mediaRelayAccessToken")
                    },
                    "mediaPolicies": {
                        "href": format!("/ucwa/oauth/v1/applications/{sid}/mediaPolicies")
                    },
                    "sendMessage": {
                        "href": format!("/ucwa/oauth/v1/applications/{sid}/communication/messaging/sendMessage")
                    },
                    "mediaNegotiation": {
                        "href": format!("/ucwa/oauth/v1/applications/{sid}/communication/media")
                    }
                }
            }
        }
    });

    (StatusCode::CREATED, Json(app_json))
}

async fn join_online_meeting(
    State(state): State<Arc<AppState>>,
    Path(sid): Path<String>,
    Json(body): Json<JoinMeetingBody>,
) -> impl IntoResponse {
    let guest_name = {
        let mut sessions = state.sessions.write().await;
        let existing_peers: Vec<(String, String)> = sessions
            .iter()
            .filter(|(other_sid, r)| *other_sid != &sid && r.meeting_uri == body.online_meeting_uri)
            .map(|(other_sid, r)| (other_sid.clone(), r.display_name.clone()))
            .collect();

        let Some(rec) = sessions.get_mut(&sid) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        rec.meeting_uri = body.online_meeting_uri.clone();
        let my_name = rec.display_name.clone();
        rec.events.push(json!({
            "link": { "rel": "participant", "href": "/participants/org-1" },
            "type": "added",
            "_embedded": {
                "participant": {
                    "uri": "sip:alice.organizer@mock.local",
                    "name": "Alice Organizer (Mock Host)",
                    "role": "Organizer",
                    "inLobby": false
                }
            }
        }));
        for (peer_sid, peer_name) in &existing_peers {
            rec.events.push(json!({
                "link": { "rel": "participant", "href": format!("/participants/{peer_sid}") },
                "type": "added",
                "_embedded": {
                    "participant": {
                        "uri": format!("sip:guest-{peer_sid}@mock.local"),
                        "name": peer_name,
                        "role": "Attendee",
                        "inLobby": false
                    }
                }
            }));
        }
        rec.events.push(json!({
            "link": { "rel": "participant", "href": format!("/participants/{sid}") },
            "type": "added",
            "_embedded": {
                "participant": {
                    "uri": format!("sip:guest-{sid}@mock.local"),
                    "name": my_name,
                    "role": "Guest",
                    "inLobby": true,
                    "anonymous": true
                }
            }
        }));
        rec.notify.notify_waiters();

        for (peer_sid, _) in &existing_peers {
            if let Some(peer) = sessions.get_mut(peer_sid) {
                peer.events.push(json!({
                    "link": { "rel": "participant", "href": format!("/participants/{sid}") },
                    "type": "added",
                    "_embedded": {
                        "participant": {
                            "uri": format!("sip:guest-{sid}@mock.local"),
                            "name": my_name,
                            "role": "Attendee",
                            "inLobby": false
                        }
                    }
                }));
                peer.notify.notify_waiters();
            }
        }
        my_name
    };

    info!(%sid, guest = %guest_name, meeting = %body.online_meeting_uri, "Mock guest joined UCWA online meeting lobby");

    let state_clone = Arc::clone(&state);
    let sid_clone = sid.clone();
    let delay = state.config.lobby_admit_delay;
    let deny_lobby = state.config.deny_lobby;
    tokio::spawn(async move {
        tokio::time::sleep(delay).await;
        let mut sessions = state_clone.sessions.write().await;
        if let Some(rec) = sessions.get_mut(&sid_clone) {
            if deny_lobby {
                rec.events.push(json!({
                    "link": { "rel": "onlineMeetingInvitation", "href": format!("/invitations/{sid_clone}") },
                    "type": "completed",
                    "_embedded": {
                        "onlineMeetingInvitation": {
                            "state": "Failed",
                            "reason": "DeniedByOrganizer"
                        }
                    }
                }));
                rec.notify.notify_waiters();
                return;
            }
            rec.events.push(json!({
                "link": { "rel": "conversation", "href": format!("/conversations/{sid_clone}") },
                "type": "updated",
                "_embedded": {
                    "conversation": {
                        "state": "Conferenced",
                        "_embedded": {
                            "messaging": {
                                "_links": {
                                    "sendMessage": {
                                        "href": format!("/ucwa/oauth/v1/applications/{sid_clone}/communication/messaging/sendMessage")
                                    },
                                    "setIsTyping": {
                                        "href": format!("/ucwa/oauth/v1/applications/{sid_clone}/communication/messaging/setIsTyping")
                                    }
                                }
                            }
                        }
                    }
                }
            }));
            rec.events.push(json!({
                "link": { "rel": "audioVideo", "href": format!("/conversations/{sid_clone}/audioVideo") },
                "type": "updated",
                "_embedded": {
                    "audioVideo": {
                        "rel": "audioVideo",
                        "state": "Disconnected",
                        "videoSourcesAllowed": "Everyone",
                        "_links": {
                            "addAudioVideo": {
                                "href": format!("/ucwa/oauth/v1/applications/{sid_clone}/communication/audioVideoInvitations?conversation={sid_clone}")
                            }
                        }
                    }
                }
            }));
            if state_clone.config.appsharing_answer_href.is_some() {
                rec.events.push(json!({
                    "link": { "rel": "applicationSharing", "href": format!("/conversations/{sid_clone}/applicationSharing") },
                    "type": "updated",
                    "_embedded": {
                        "applicationSharing": {
                            "rel": "applicationSharing",
                            "state": "Connected",
                            "presenterName": "Alice Organizer (Mock Host)",
                            "_links": {
                                "addApplicationSharing": {
                                    "href": format!("/ucwa/oauth/v1/applications/{sid_clone}/communication/applicationSharingInvitations?conversation={sid_clone}")
                                },
                                "applicationSharingSession": {
                                    "href": format!("/ucwa/oauth/v1/applications/{sid_clone}/communication/applicationSharingSession")
                                }
                            }
                        }
                    }
                }));
            }
            rec.events.push(json!({
                "link": { "rel": "message", "href": format!("/messages/{}", Uuid::new_v4()) },
                "type": "added",
                "_embedded": {
                    "message": {
                        "senderName": "Alice Organizer (Mock Host)",
                        "senderId": "sip:alice.organizer@mock.local",
                        "direction": "Incoming",
                        "text": format!("Welcome to the Skype for Business 2019 mock meeting, {guest_name}!")
                    }
                }
            }));
            rec.notify.notify_waiters();
        }
    });

    StatusCode::CREATED.into_response()
}

async fn poll_events(
    State(state): State<Arc<AppState>>,
    Path(sid): Path<String>,
    Query(query): Query<EventsQuery>,
) -> impl IntoResponse {
    for _ in 0..2 {
        let notify = {
            let sessions = state.sessions.read().await;
            let Some(rec) = sessions.get(&sid) else {
                return (StatusCode::NOT_FOUND, "unknown session").into_response();
            };
            if rec.events.len() > query.ack {
                let slice = rec.events[query.ack..].to_vec();
                let next_ack = rec.events.len();
                let batch = json!({
                    "_links": {
                        "self": { "href": format!("/ucwa/oauth/v1/applications/{sid}/events?ack={}", query.ack) },
                        "next": { "href": format!("/ucwa/oauth/v1/applications/{sid}/events?ack={next_ack}") }
                    },
                    "sender": [
                        {
                            "rel": "conversation",
                            "href": format!("/conversations/{sid}"),
                            "events": slice
                        }
                    ]
                });
                return (StatusCode::OK, Json(batch)).into_response();
            }
            Arc::clone(&rec.notify)
        };

        // Register waiter BEFORE re-checking events to eliminate any lost-wakeup window
        // between dropping `sessions.read()` and polling `notify.notified()`.
        let notified = notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();

        {
            let sessions = state.sessions.read().await;
            if let Some(rec) = sessions.get(&sid)
                && rec.events.len() > query.ack
            {
                let slice = rec.events[query.ack..].to_vec();
                let next_ack = rec.events.len();
                let batch = json!({
                    "_links": {
                        "self": { "href": format!("/ucwa/oauth/v1/applications/{sid}/events?ack={}", query.ack) },
                        "next": { "href": format!("/ucwa/oauth/v1/applications/{sid}/events?ack={next_ack}") }
                    },
                    "sender": [
                        {
                            "rel": "conversation",
                            "href": format!("/conversations/{sid}"),
                            "events": slice
                        }
                    ]
                });
                return (StatusCode::OK, Json(batch)).into_response();
            }
        }

        let _ = tokio::time::timeout(Duration::from_secs(10), notified).await;
    }

    let empty = json!({
        "_links": {
            "self": { "href": format!("/ucwa/oauth/v1/applications/{sid}/events?ack={}", query.ack) },
            "next": { "href": format!("/ucwa/oauth/v1/applications/{sid}/events?ack={}", query.ack) }
        },
        "sender": []
    });
    (StatusCode::OK, Json(empty)).into_response()
}

async fn post_chat_plain(
    State(state): State<Arc<AppState>>,
    Path(sid): Path<String>,
    body: String,
) -> impl IntoResponse {
    let other_peers = {
        let mut sessions = state.sessions.write().await;
        let Some(rec) = sessions.get(&sid) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let sender_name = rec.display_name.clone();
        let meeting_uri = rec.meeting_uri.clone();
        let other_peers: Vec<String> = sessions
            .iter()
            .filter(|(other_sid, r)| *other_sid != &sid && r.meeting_uri == meeting_uri)
            .map(|(other_sid, _)| other_sid.clone())
            .collect();

        let msg_id = Uuid::new_v4();
        if let Some(sender) = sessions.get_mut(&sid) {
            sender.events.push(json!({
                "link": { "rel": "message", "href": format!("/messages/{msg_id}") },
                "type": "added",
                "_embedded": {
                    "message": {
                        "senderName": sender_name,
                        "senderId": format!("sip:guest-{sid}@mock.local"),
                        "direction": "Outgoing",
                        "text": body
                    }
                }
            }));
            sender.notify.notify_waiters();
        }

        // Broadcast to all other participants in the same meeting room and clear sender's typing indicator
        for peer_sid in &other_peers {
            if let Some(peer) = sessions.get_mut(peer_sid) {
                peer.events.push(json!({
                    "link": {
                        "rel": "participantIsTyping",
                        "href": format!("/typing/{sid}"),
                        "title": sender_name
                    },
                    "type": "deleted"
                }));
                peer.events.push(json!({
                    "link": { "rel": "message", "href": format!("/messages/{msg_id}") },
                    "type": "added",
                    "_embedded": {
                        "message": {
                            "senderName": sender_name,
                            "senderId": format!("sip:guest-{sid}@mock.local"),
                            "direction": "Incoming",
                            "text": body
                        }
                    }
                }));
                peer.notify.notify_waiters();
            }
        }
        other_peers
    };

    // When solo in the room (or auto_reply_bot enabled with no other peers), simulate a friendly
    // typing indicator + reply from the mock host so solo testing feels interactive.
    if state.config.auto_reply_bot && other_peers.is_empty() {
        let state_bg = Arc::clone(&state);
        let sid_bg = sid.clone();
        let reply_text = format!("Received: \"{body}\"");
        tokio::spawn(async move {
            {
                let mut sessions = state_bg.sessions.write().await;
                if let Some(rec) = sessions.get_mut(&sid_bg) {
                    rec.events.push(json!({
                        "link": {
                            "rel": "participantIsTyping",
                            "href": "/typing/org-1",
                            "title": "Alice Organizer (Mock Host)"
                        },
                        "type": "added",
                        "_embedded": {
                            "participantIsTyping": {
                                "_embedded": {
                                    "participant": { "name": "Alice Organizer (Mock Host)" }
                                }
                            }
                        }
                    }));
                    rec.notify.notify_waiters();
                }
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
            let mut sessions = state_bg.sessions.write().await;
            if let Some(rec) = sessions.get_mut(&sid_bg) {
                rec.events.push(json!({
                    "link": {
                        "rel": "participantIsTyping",
                        "href": "/typing/org-1",
                        "title": "Alice Organizer (Mock Host)"
                    },
                    "type": "deleted"
                }));
                rec.events.push(json!({
                    "link": { "rel": "message", "href": format!("/messages/{}", Uuid::new_v4()) },
                    "type": "added",
                    "_embedded": {
                        "message": {
                            "senderName": "Alice Organizer (Mock Host)",
                            "senderId": "sip:alice.organizer@mock.local",
                            "direction": "Incoming",
                            "text": reply_text
                        }
                    }
                }));
                rec.notify.notify_waiters();
            }
        });
    }

    StatusCode::CREATED.into_response()
}

async fn post_set_is_typing(
    State(state): State<Arc<AppState>>,
    Path(sid): Path<String>,
) -> impl IntoResponse {
    let mut sessions = state.sessions.write().await;
    let Some(rec) = sessions.get(&sid) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let sender_name = rec.display_name.clone();
    let meeting_uri = rec.meeting_uri.clone();
    let other_peers: Vec<String> = sessions
        .iter()
        .filter(|(other_sid, r)| *other_sid != &sid && r.meeting_uri == meeting_uri)
        .map(|(other_sid, _)| other_sid.clone())
        .collect();

    for peer_sid in other_peers {
        if let Some(peer) = sessions.get_mut(&peer_sid) {
            peer.events.push(json!({
                "link": {
                    "rel": "participantIsTyping",
                    "href": format!("/typing/{sid}"),
                    "title": sender_name
                },
                "type": "added",
                "_embedded": {
                    "participantIsTyping": {
                        "_embedded": {
                            "participant": { "name": sender_name }
                        }
                    }
                }
            }));
            peer.notify.notify_waiters();
        }
    }
    StatusCode::NO_CONTENT.into_response()
}

async fn post_media(
    State(state): State<Arc<AppState>>,
    Path(sid): Path<String>,
    Json(req): Json<MediaNegotiationRequest>,
) -> impl IntoResponse {
    let sessions = state.sessions.read().await;
    if !sessions.contains_key(&sid) {
        return StatusCode::NOT_FOUND.into_response();
    }

    let answer = MediaNegotiationResponse {
        modality: req.modality,
        sdp_answer: "v=0\r\no=- 99999 1 IN IP4 127.0.0.1\r\ns=mock-avmcu\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=audio 50004 RTP/SAVP 9 0\r\na=rtpmap:9 G722/8000\r\na=rtpmap:0 PCMU/8000\r\na=sendrecv\r\n".into(),
        turn_credentials: Some(TurnCredentials {
            server_fqdn: state.config.server_fqdn.clone(),
            udp_port: 3478,
            tcp_port: 443,
            username: "mock-mras-user".into(),
            password: "mock-mras-password".into(),
            duration_secs: 480,
        }),
    };

    (StatusCode::OK, Json(answer)).into_response()
}

async fn post_audio_video_invitation(
    State(state): State<Arc<AppState>>,
    Path(sid): Path<String>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let offer_href = match body
        .pointer("/_links/mediaOffer/href")
        .and_then(Value::as_str)
    {
        Some(h) => h.to_string(),
        None => {
            return (StatusCode::BAD_REQUEST, "missing _links.mediaOffer.href").into_response();
        }
    };

    let mut sessions = state.sessions.write().await;
    let meeting_uri = match sessions.get_mut(&sid) {
        Some(rec) => {
            rec.av_offer_href = Some(offer_href.clone());
            rec.meeting_uri.clone()
        }
        None => return StatusCode::NOT_FOUND.into_response(),
    };

    // Find another participant in the same meeting who already submitted an A/V offer
    let peer_match: Option<(String, String)> = sessions
        .iter()
        .find(|(other_sid, rec)| {
            *other_sid != &sid && rec.meeting_uri == meeting_uri && rec.av_offer_href.is_some()
        })
        .map(|(other_sid, rec)| (other_sid.clone(), rec.av_offer_href.clone().unwrap()));

    if let Some((peer_sid, peer_offer_href)) = peer_match {
        // Deliver peer's SDP offer as our mediaAnswer
        if let Some(me) = sessions.get_mut(&sid) {
            me.events.push(json!({
                "link": { "rel": "audioVideoNegotiation", "href": format!("/conversations/{sid}/audioVideo/negotiation") },
                "type": "completed",
                "_embedded": {
                    "audioVideoNegotiation": {
                        "state": "Connected",
                        "_links": {
                            "mediaAnswer": { "href": peer_offer_href },
                            "audioVideoSession": {
                                "href": format!("/ucwa/oauth/v1/applications/{sid}/communication/audioVideoSession")
                            },
                            "renegotiations": {
                                "href": format!("/ucwa/oauth/v1/applications/{sid}/communication/audioVideoSession/renegotiations")
                            }
                        }
                    }
                }
            }));
            me.events.push(json!({
                "link": { "rel": "audioVideoSession", "href": format!("/ucwa/oauth/v1/applications/{sid}/communication/audioVideoSession") },
                "type": "added"
            }));
            me.notify.notify_waiters();
        }
        // Deliver our SDP offer as peer's mediaAnswer
        if let Some(peer) = sessions.get_mut(&peer_sid) {
            peer.events.push(json!({
                "link": { "rel": "audioVideoNegotiation", "href": format!("/conversations/{peer_sid}/audioVideo/negotiation") },
                "type": "completed",
                "_embedded": {
                    "audioVideoNegotiation": {
                        "state": "Connected",
                        "_links": {
                            "mediaAnswer": { "href": offer_href },
                            "audioVideoSession": {
                                "href": format!("/ucwa/oauth/v1/applications/{peer_sid}/communication/audioVideoSession")
                            },
                            "renegotiations": {
                                "href": format!("/ucwa/oauth/v1/applications/{peer_sid}/communication/audioVideoSession/renegotiations")
                            }
                        }
                    }
                }
            }));
            peer.events.push(json!({
                "link": { "rel": "audioVideoSession", "href": format!("/ucwa/oauth/v1/applications/{peer_sid}/communication/audioVideoSession") },
                "type": "added"
            }));
            peer.notify.notify_waiters();
        }
        info!(%sid, %peer_sid, "Brokered two-client addAudioVideo SDP offer/answer");
    } else {
        info!(%sid, "Stored addAudioVideo SDP offer, waiting for peer client");
    }

    StatusCode::CREATED.into_response()
}

async fn get_media_relay_token(
    State(state): State<Arc<AppState>>,
    Path(sid): Path<String>,
) -> impl IntoResponse {
    if !state.sessions.read().await.contains_key(&sid) {
        return StatusCode::NOT_FOUND.into_response();
    }
    (
        StatusCode::OK,
        Json(json!({
            "username": "mock-mras-user",
            "password": "mock-mras-password",
            "duration": 480,
            "relays": [
                {
                    "hostName": state.config.server_fqdn,
                    "udpPort": 3478,
                    "tcpPort": 443,
                    "location": "Internet"
                }
            ]
        })),
    )
        .into_response()
}

async fn get_media_policies(
    State(state): State<Arc<AppState>>,
    Path(sid): Path<String>,
) -> impl IntoResponse {
    if !state.sessions.read().await.contains_key(&sid) {
        return StatusCode::NOT_FOUND.into_response();
    }
    (
        StatusCode::OK,
        Json(json!({
            "allowIPAudio": true,
            "allowIPVideo": true,
            "maxVideoRateAllowed": "Hd720p15M"
        })),
    )
        .into_response()
}

async fn post_application_sharing_invitation(
    State(state): State<Arc<AppState>>,
    Path(sid): Path<String>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let Some(answer_href) = state.config.appsharing_answer_href.clone() else {
        return (StatusCode::NOT_FOUND, "applicationSharing disabled").into_response();
    };
    let offer_href = match body
        .pointer("/_links/mediaOffer/href")
        .and_then(Value::as_str)
    {
        Some(h) => h.to_string(),
        None => {
            return (StatusCode::BAD_REQUEST, "missing _links.mediaOffer.href").into_response();
        }
    };
    if let Some(decoded) = conflux_sfb::ucwa::decode_data_uri_sdp(&offer_href) {
        *state.appsharing_offer_sdp.write().await = Some(decoded);
        state.appsharing_offer_notify.notify_waiters();
    }
    let mut sessions = state.sessions.write().await;
    let Some(rec) = sessions.get_mut(&sid) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    rec.events.push(json!({
        "link": { "rel": "applicationSharingNegotiation", "href": format!("/conversations/{sid}/applicationSharing/negotiation") },
        "type": "completed",
        "_embedded": {
            "applicationSharingNegotiation": {
                "state": "Connected",
                "_links": {
                    "mediaAnswer": { "href": answer_href },
                    "renegotiations": {
                        "href": format!("/ucwa/oauth/v1/applications/{sid}/communication/applicationSharingSession/renegotiations")
                    }
                }
            }
        }
    }));
    rec.notify.notify_waiters();
    info!(%sid, "Answered mock addApplicationSharing invitation");
    StatusCode::CREATED.into_response()
}

async fn get_audio_video_session(Path(sid): Path<String>) -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(json!({
            "_links": {
                "self": { "href": format!("/ucwa/oauth/v1/applications/{sid}/communication/audioVideoSession") },
                "renegotiations": {
                    "href": format!("/ucwa/oauth/v1/applications/{sid}/communication/audioVideoSession/renegotiations")
                }
            }
        })),
    )
}

async fn post_audio_video_renegotiation() -> impl IntoResponse {
    StatusCode::CREATED
}

async fn post_application_sharing_renegotiation() -> impl IntoResponse {
    StatusCode::CREATED
}

async fn delete_application(
    State(state): State<Arc<AppState>>,
    Path(sid): Path<String>,
) -> impl IntoResponse {
    let mut sessions = state.sessions.write().await;
    if let Some(removed) = sessions.remove(&sid) {
        let meeting_uri = removed.meeting_uri;
        let name = removed.display_name;
        for peer in sessions.values_mut() {
            if peer.meeting_uri == meeting_uri && !meeting_uri.is_empty() {
                peer.events.push(json!({
                    "link": {
                        "rel": "participant",
                        "href": format!("/participants/{sid}"),
                        "title": name
                    },
                    "type": "deleted"
                }));
                peer.notify.notify_waiters();
            }
        }
    }
    StatusCode::NO_CONTENT
}
