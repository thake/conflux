mod event_loop;
#[cfg(test)]
mod security_tests;
#[cfg(test)]
mod tests;

use crate::conference::{MeetingEvent, MeetingState, Participant};
use crate::error::{Result, SfbError};
use crate::launcher::{JoinLauncherInfo, fetch_join_launcher};
use crate::media_negotiation::{
    AppSharingRole, MediaModality, MediaNegotiationRequest, MediaNegotiationResponse,
    MediaPolicies, MediaRelayAccessToken, SrtpKeyMaterial, build_application_sharing_sdp_offer,
};
use crate::meeting_url::MeetingUrl;
use crate::ucwa::{AnonymousSession, OAuthChallenge, UcwaAuth, UcwaClient};
use rand::Rng;
use reqwest::Client;
use std::sync::Arc;
use tokio::sync::{RwLock, broadcast};
use tokio::task::JoinHandle;
use tracing::{info, warn};

/// Result of a read-only `probe()` against a Skype for Business server.
#[derive(Debug, Clone)]
pub struct ProbeReport {
    pub meeting_url: MeetingUrl,
    pub launcher: JoinLauncherInfo,
    pub oauth_challenge: Option<OAuthChallenge>,
}

/// Local ICE-TCP & SDES-SRTP parameters for an outbound `applicationSharing` viewer offer.
#[derive(Debug, Clone)]
pub struct AppSharingOffer {
    pub local_ip: String,
    pub public_ip: Option<String>,
    pub local_port: u16,
    pub ice_ufrag: String,
    pub ice_pwd: String,
    pub local_srtp_key: SrtpKeyMaterial,
    pub role: AppSharingRole,
}

/// Cloneable handle for invoking UCWA/C3P organizer moderation actions without borrowing
/// [`MeetingClient`].
#[derive(Clone)]
pub struct SfbModerationHandle {
    ucwa: UcwaClient,
    session: Arc<RwLock<Option<AnonymousSession>>>,
}

impl SfbModerationHandle {
    async fn resolve_ucwa_participant_action(
        &self,
        participant_id: &str,
        action: &str,
    ) -> Result<(String, UcwaAuth)> {
        let sess = self
            .session
            .read()
            .await
            .clone()
            .ok_or(SfbError::NotConnected)?;
        let trimmed = participant_id.trim();
        let url = if trimmed.starts_with("http://")
            || trimmed.starts_with("https://")
            || trimmed.starts_with('/')
        {
            let target = format!("{}/{action}", trimmed.trim_end_matches('/'));
            crate::ucwa::resolve_href(&sess.origin, &target).ok_or_else(|| {
                SfbError::Ucwa(format!(
                    "rejected cross-origin or invalid UCWA participant action URL for '{action}'"
                ))
            })?
        } else {
            let base = sess.app_self_url.trim_end_matches('/');
            format!("{base}/communication/conversations/participants/{trimmed}/{action}")
        };
        Ok((url, sess.auth()))
    }

    pub async fn mute_participant(&self, participant_id: &str, muted: bool) -> Result<()> {
        let trimmed = participant_id.trim().trim_end_matches('/');
        let base_id = trimmed.strip_suffix("/audio").unwrap_or(trimmed);
        let action = if muted { "audio/mute" } else { "audio/unmute" };
        let (url, auth) = self
            .resolve_ucwa_participant_action(base_id, action)
            .await?;
        let action_name = if muted { "muteAudio" } else { "unmuteAudio" };
        self.ucwa
            .post_organizer_action(&url, &auth, action_name)
            .await
    }

    pub async fn mute_all(&self) -> Result<()> {
        let sess = self
            .session
            .read()
            .await
            .clone()
            .ok_or(SfbError::NotConnected)?;
        let url = sess
            .enable_audience_mute_lock_url
            .clone()
            .or_else(|| {
                sess.conversation_url
                    .as_ref()
                    .map(|c| format!("{}/enableAudienceMuteLock", c.trim_end_matches('/')))
            })
            .unwrap_or_else(|| {
                format!(
                    "{}/communication/conversations/enableAudienceMuteLock",
                    sess.app_self_url.trim_end_matches('/')
                )
            });
        self.ucwa
            .post_organizer_action(&url, &sess.auth(), "enableAudienceMuteLock")
            .await
    }

    pub async fn admit_lobby_guest(&self, participant_id: &str, allow: bool) -> Result<()> {
        let action = if allow { "admit" } else { "reject" };
        let (url, auth) = self
            .resolve_ucwa_participant_action(participant_id, action)
            .await?;
        self.ucwa.post_organizer_action(&url, &auth, action).await
    }

    pub async fn eject_participant(&self, participant_id: &str) -> Result<()> {
        let (url, auth) = self
            .resolve_ucwa_participant_action(participant_id, "eject")
            .await?;
        self.ucwa.post_organizer_action(&url, &auth, "eject").await
    }

    pub async fn promote_participant(&self, participant_id: &str) -> Result<()> {
        let (url, auth) = self
            .resolve_ucwa_participant_action(participant_id, "promote")
            .await?;
        self.ucwa
            .post_organizer_action(&url, &auth, "promote")
            .await
    }
}

#[derive(Debug, Clone)]
enum CachedOAuthProbe {
    NotProbed,
    Challenge(OAuthChallenge),
    Unavailable(String),
}

type CachedProbe = (
    String,
    std::time::Instant,
    JoinLauncherInfo,
    CachedOAuthProbe,
);

/// High-level asynchronous Skype for Business 2019 anonymous meeting client.
pub struct MeetingClient {
    http: Client,
    ucwa: UcwaClient,
    events_tx: broadcast::Sender<MeetingEvent>,
    state: Arc<RwLock<MeetingState>>,
    session: Arc<RwLock<Option<AnonymousSession>>>,
    vbss_enabled: Arc<std::sync::atomic::AtomicBool>,
    participants: Arc<RwLock<Vec<Participant>>>,
    last_probe: Arc<RwLock<Option<CachedProbe>>>,
    poll_task: Option<JoinHandle<()>>,
}

impl Drop for MeetingClient {
    fn drop(&mut self) {
        if let Some(task) = self.poll_task.take() {
            task.abort();
        }
    }
}

impl MeetingClient {
    pub fn new() -> Result<Self> {
        let mut default_headers = reqwest::header::HeaderMap::new();
        default_headers.insert(
            reqwest::header::ACCEPT,
            reqwest::header::HeaderValue::from_static("application/json"),
        );
        default_headers.insert(
            reqwest::header::CONNECTION,
            reqwest::header::HeaderValue::from_static("keep-alive"),
        );
        default_headers.insert(
            reqwest::header::ACCEPT_LANGUAGE,
            reqwest::header::HeaderValue::from_static(conflux_common::BROWSER_ACCEPT_LANGUAGE),
        );
        // Note: Do NOT attach browser CORS headers (`Origin`, `X-Ms-Origin`, `Sec-Fetch-*`,
        // `sec-ch-ua*`) to default UCWA requests: real Skype for Business Server 2019 enforces
        // `CsWebServiceConfiguration.CrossDomainAuthorizationList` whenever `X-Ms-Origin` is
        // present, returning HTTP 403 Forbidden before the 401 MsRtcOAuth challenge.
        // Security redirect policy: forbid `https -> http` downgrades globally and block
        // cross-origin redirects on authenticated UCWA/WebTicket endpoints so `X-MS-WebTicket`
        // or POST credentials can never leak across origins.
        let redirect_policy = reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 10 {
                return attempt.error("too many redirects");
            }
            if let Some(prev) = attempt.previous().last() {
                if prev.scheme() == "https" && attempt.url().scheme() != "https" {
                    return attempt.error("refusing https -> http redirect downgrade");
                }
                let prev_path = prev.path();
                let is_api_path = prev_path.starts_with("/ucwa/")
                    || prev_path.starts_with("/WebTicket/")
                    || prev_path.starts_with("/webticket/");
                if is_api_path && prev.origin() != attempt.url().origin() {
                    return attempt
                        .error("refusing cross-origin redirect on UCWA/WebTicket endpoint");
                }
            }
            attempt.follow()
        });
        let http = Client::builder()
            .http1_title_case_headers()
            .cookie_store(true)
            .redirect(redirect_policy)
            .tcp_keepalive(Some(std::time::Duration::from_secs(30)))
            .tcp_keepalive_interval(Some(std::time::Duration::from_secs(15)))
            .tcp_keepalive_retries(Some(3))
            .user_agent(crate::launcher::WINDOWS_BROWSER_UA)
            .default_headers(default_headers)
            .connect_timeout(std::time::Duration::from_secs(15))
            .timeout(std::time::Duration::from_secs(120))
            .build()?;
        let ucwa = UcwaClient::new(http.clone());
        let (events_tx, _) = broadcast::channel(256);
        Ok(Self {
            http,
            ucwa,
            events_tx,
            state: Arc::new(RwLock::new(MeetingState::Disconnected)),
            session: Arc::new(RwLock::new(None)),
            vbss_enabled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            participants: Arc::new(RwLock::new(Vec::new())),
            last_probe: Arc::new(RwLock::new(None)),
            poll_task: None,
        })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<MeetingEvent> {
        self.events_tx.subscribe()
    }

    pub async fn state(&self) -> MeetingState {
        self.state.read().await.clone()
    }

    pub async fn participants(&self) -> Vec<Participant> {
        self.participants.read().await.clone()
    }

    /// Read-only probe of a `meet.` URL: inspects Join Launcher HTML + discovers `MsRtcOAuth` token URL.
    pub async fn probe(&self, raw_url: &str) -> Result<ProbeReport> {
        let meeting_url = MeetingUrl::parse(raw_url)?;
        let launcher = fetch_join_launcher(&self.http, &meeting_url).await?;
        let (oauth_challenge, cached_oauth) =
            if let Some(ucwa_url) = launcher.ucwa_public_url.as_deref() {
                match self.ucwa.discover_oauth_challenge(ucwa_url).await {
                    Ok(c) => (Some(c.clone()), CachedOAuthProbe::Challenge(c)),
                    Err(e) => (None, CachedOAuthProbe::Unavailable(e.to_string())),
                }
            } else {
                (None, CachedOAuthProbe::NotProbed)
            };
        *self.last_probe.write().await = Some((
            meeting_url.launcher_url(),
            std::time::Instant::now(),
            launcher.clone(),
            cached_oauth,
        ));
        Ok(ProbeReport {
            meeting_url,
            launcher,
            oauth_challenge,
        })
    }

    /// Join a Skype for Business 2019 meeting anonymously as a guest using the real UCWA 2.0 flow:
    /// 1. Fetch Join Launcher (`sb-data-*` / `escapedXML`) (reusing a recent `probe()` if present)
    /// 2. Discover `MsRtcOAuth` `/WebTicket/oauthtoken` endpoint
    /// 3. Request anonymous Bearer token (`grant_type=urn:microsoft.rtc:anonmeeting`)
    /// 4. Create UCWA 2.0 application
    /// 5. Invoke `joinOnlineMeeting` & start UCWA event channel long-polling
    pub async fn join(&mut self, raw_url: &str, display_name: &str) -> Result<AnonymousSession> {
        self.set_state(MeetingState::Resolving).await;
        let meeting = MeetingUrl::parse(raw_url)?;
        let launcher_url = meeting.launcher_url();
        let cached = {
            let mut guard = self.last_probe.write().await;
            if let Some((cached_url, at, _, _)) = guard.as_ref()
                && *cached_url == launcher_url
                && at.elapsed() < std::time::Duration::from_secs(30)
            {
                guard.take().map(|(_, _, l, c)| (l, c))
            } else {
                None
            }
        };
        let (launcher, cached_oauth) = match cached {
            Some((l, c)) => (l, c),
            None => (
                fetch_join_launcher(&self.http, &meeting).await?,
                CachedOAuthProbe::NotProbed,
            ),
        };

        if !launcher.valid_meeting {
            self.set_state(MeetingState::Disconnected).await;
            return Err(SfbError::InvalidMeeting {
                code: launcher.error_code,
                detail: launcher
                    .diag_info
                    .unwrap_or_else(|| "Server rejected meeting URL".into()),
            });
        }

        let conference_uri = launcher
            .conference_uri
            .or_else(|| meeting.inferred_conference_uri())
            .ok_or_else(|| {
                SfbError::InvalidMeetingUrl(
                    "could not determine conference URI (missing meeting ID?)".into(),
                )
            })?;

        let ucwa_public_url = launcher
            .ucwa_public_url
            .unwrap_or_else(|| format!("{}/ucwa/oauth/v1/applications", meeting.origin()));

        self.set_state(MeetingState::Joining).await;

        let oauth_attempt: Result<AnonymousSession> = async {
            let challenge = match cached_oauth {
                CachedOAuthProbe::Challenge(c) => c,
                CachedOAuthProbe::Unavailable(reason) => return Err(SfbError::Ucwa(reason)),
                CachedOAuthProbe::NotProbed => {
                    self.ucwa.discover_oauth_challenge(&ucwa_public_url).await?
                }
            };
            info!(token_url = %challenge.token_url, "Discovered MsRtcOAuth anonymous token endpoint");

            let token = self
                .ucwa
                .request_anonymous_token(
                    &challenge.token_url,
                    &conference_uri,
                    launcher.conference_key.as_deref(),
                )
                .await?;
            info!(
                identity = ?token.ms_rtc_identity,
                expires_in = token.expires_in,
                "Acquired anonymous Bearer token"
            );

            self.ucwa
                .create_application(&ucwa_public_url, &token, display_name)
                .await
        }
        .await;

        let session = match oauth_attempt {
            Ok(sess) => sess,
            Err(oauth_err) => {
                // Only attempt SOAP WebTicket fallback for UCWA/auth rejections — not raw
                // transport/DNS/TLS errors (which would double timeout latency).
                if matches!(oauth_err, SfbError::Http(_)) {
                    self.set_state(MeetingState::Disconnected).await;
                    return Err(oauth_err);
                }
                // Hardened enterprise reverse proxies sometimes disable `/ucwa/oauth/*` externally
                // while allowing SOAP WS-Trust WebTickets (`/WebTicket/WebTicketService.svc/Anon`)
                // against `/ucwa/v1/applications`. Fall back automatically before failing.
                let ucwa_v1_url = crate::ucwa::derive_ucwa_v1_url(
                    launcher.ucwa_ext_url.as_deref(),
                    &ucwa_public_url,
                    &meeting.origin(),
                );
                warn!(
                    error = %oauth_err,
                    %ucwa_v1_url,
                    "UCWA OAuth anonymous join failed; falling back to SOAP WebTicket /ucwa/v1/applications"
                );
                let fallback_res: Result<AnonymousSession> = async {
                    let webticket_url = crate::ucwa::derive_webticket_anon_url(&ucwa_v1_url)?;
                    let token = self
                        .ucwa
                        .request_anonymous_webticket(
                            &webticket_url,
                            &ucwa_v1_url,
                            &conference_uri,
                            launcher.conference_key.as_deref(),
                        )
                        .await?;
                    info!(
                        expires_in = token.expires_in,
                        "Acquired anonymous Compressed Web Ticket (X-MS-WebTicket)"
                    );
                    self.ucwa
                        .create_application(&ucwa_v1_url, &token, display_name)
                        .await
                }
                .await;
                match fallback_res {
                    Ok(sess) => sess,
                    Err(wt_err) => {
                        warn!(
                            error = %wt_err,
                            "SOAP WebTicket /ucwa/v1/applications fallback also failed"
                        );
                        self.set_state(MeetingState::Disconnected).await;
                        return Err(SfbError::Ucwa(format!(
                            "{oauth_err}; SOAP WebTicket fallback also failed: {wt_err}"
                        )));
                    }
                }
            }
        };

        self.vbss_enabled
            .store(session.vbss_enabled, std::sync::atomic::Ordering::Release);
        *self.session.write().await = Some(session.clone());
        let auth = session.auth();
        let poll_started = Arc::new(tokio::sync::Notify::new());
        self.start_event_loop(
            session.origin.clone(),
            session.events_url.clone(),
            auth.clone(),
            session.display_name.clone(),
            Arc::clone(&poll_started),
        );
        // Ensure GET /events?ack=1 is dispatched BEFORE POST /onlineMeetingInvitations,
        // matching the official SfB client and avoiding startup event races.
        poll_started.notified().await;
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;

        if let Some(join_url) = session.join_online_meeting_url.as_deref() {
            info!(%join_url, %conference_uri, "Invoking UCWA joinOnlineMeeting");
            if let Err(e) = self
                .ucwa
                .join_online_meeting(join_url, &auth, &conference_uri, display_name)
                .await
            {
                if let Some(h) = self.poll_task.take() {
                    h.abort();
                }
                self.session.write().await.take();
                let _ = self
                    .ucwa
                    .delete_application(&session.app_self_url, &auth)
                    .await;
                self.set_state(MeetingState::Disconnected).await;
                return Err(e);
            }
        }

        let cur_state = self.state.read().await.clone();
        if !matches!(
            cur_state,
            MeetingState::Connected
                | MeetingState::Denied { .. }
                | MeetingState::Disconnected
                | MeetingState::Left
        ) {
            self.set_state(MeetingState::InLobby {
                message: "Connecting to conference / waiting in lobby...".into(),
            })
            .await;
        }

        Ok(session)
    }

    /// Notify remote participants that the local user is typing (UCWA `setIsTyping`).
    pub async fn send_typing_indicator(&self) -> Result<()> {
        let sess = {
            let guard = self.session.read().await;
            guard.clone()
        };
        if let Some(s) = sess
            && let Some(url) = &s.set_is_typing_url
        {
            let _ = self.ucwa.send_is_typing(url, &s.auth()).await;
        }
        Ok(())
    }

    /// Send a meeting chat message via UCWA `sendMessage`.
    ///
    /// On real SfB Server 2019/SE, `addMessaging` completes asynchronously ~50–300ms after
    /// `conversation` transitions to `Connected`, so wait briefly for `send_message_url` to
    /// appear before failing.
    pub async fn send_chat(&self, text: &str) -> Result<()> {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        let (send_url, auth) = loop {
            let sess = self
                .session
                .read()
                .await
                .clone()
                .ok_or(SfbError::NotConnected)?;
            if let Some(url) = sess.send_message_url.clone() {
                break (url, sess.auth());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(SfbError::Ucwa(
                    "messaging sendMessage link not yet available for this conference".into(),
                ));
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        };
        self.ucwa.send_chat_plain(&send_url, &auth, text).await
    }

    /// Returns a lightweight cloneable handle for UCWA/C3P organizer moderation actions.
    pub fn moderation_handle(&self) -> SfbModerationHandle {
        SfbModerationHandle {
            ucwa: self.ucwa.clone(),
            session: Arc::clone(&self.session),
        }
    }

    /// UCWA/C3P organizer control: mute or unmute a participant.
    pub async fn mute_participant(&self, participant_id: &str, muted: bool) -> Result<()> {
        self.moderation_handle()
            .mute_participant(participant_id, muted)
            .await
    }

    /// UCWA/C3P organizer control: mute all attendees (`muteAll`).
    pub async fn mute_all(&self) -> Result<()> {
        self.moderation_handle().mute_all().await
    }

    /// UCWA/C3P organizer control: admit (`accept`) or deny (`reject`) a lobby guest.
    pub async fn admit_lobby_guest(&self, participant_id: &str, allow: bool) -> Result<()> {
        self.moderation_handle()
            .admit_lobby_guest(participant_id, allow)
            .await
    }

    /// UCWA/C3P organizer control: eject (kick) a participant from the meeting.
    pub async fn eject_participant(&self, participant_id: &str) -> Result<()> {
        self.moderation_handle()
            .eject_participant(participant_id)
            .await
    }

    /// UCWA/C3P organizer control: promote an attendee to Presenter role.
    pub async fn promote_participant(&self, participant_id: &str) -> Result<()> {
        self.moderation_handle()
            .promote_participant(participant_id)
            .await
    }

    /// Fetch MRAS ([MS-TURN]) relay credentials for this active UCWA session.
    pub async fn fetch_media_relay_token(&self) -> Result<MediaRelayAccessToken> {
        let sess = self
            .session
            .read()
            .await
            .clone()
            .ok_or(SfbError::NotConnected)?;
        let url = sess.media_relay_token_url.as_deref().ok_or_else(|| {
            SfbError::MediaNegotiation("mediaRelayAccessToken link not advertised by server".into())
        })?;
        self.ucwa.fetch_media_relay_token(url, &sess.auth()).await
    }

    /// Fetch UCWA `mediaPolicies` for this active session.
    pub async fn fetch_media_policies(&self) -> Result<MediaPolicies> {
        let sess = self
            .session
            .read()
            .await
            .clone()
            .ok_or(SfbError::NotConnected)?;
        let url = sess.media_policies_url.as_deref().ok_or_else(|| {
            SfbError::MediaNegotiation("mediaPolicies link not advertised by server".into())
        })?;
        self.ucwa.fetch_media_policies(url, &sess.auth()).await
    }

    /// Sends a mid-call SDP renegotiation offer (`audioVideoSession/renegotiations`) to toggle
    /// outbound video (`a=sendrecv` <-> `a=recvonly`) cleanly without freezing remote participants.
    pub async fn renegotiate_audio_video(&self, sdp_offer: &str) -> Result<()> {
        let (reneg_url, auth) = {
            let guard = self.session.read().await;
            let sess = guard.as_ref().ok_or(SfbError::NotConnected)?;
            let url = sess.renegotiations_url.clone().ok_or_else(|| {
                SfbError::MediaNegotiation(
                    "audioVideoSession renegotiations URL not yet discovered".into(),
                )
            })?;
            (url, sess.auth())
        };
        self.ucwa
            .renegotiate_audio_video(&reneg_url, &auth, sdp_offer)
            .await
    }

    /// Send a UCWA 2.0 `addAudioVideo` invitation with an SDES-SRTP SDP offer.
    /// The remote SDP answer arrives asynchronously via `MeetingEvent::AudioVideoNegotiated`.
    pub async fn add_audio_video(&self, sdp_offer: &str) -> Result<()> {
        let sess = self
            .session
            .read()
            .await
            .clone()
            .ok_or(SfbError::NotConnected)?;
        let av_url = sess.add_audio_video_url.as_deref().ok_or_else(|| {
            SfbError::MediaNegotiation(
                "addAudioVideo endpoint not yet advertised by conference".into(),
            )
        })?;
        self.ucwa
            .add_audio_video(av_url, &sess.auth(), sdp_offer)
            .await
    }

    /// Non-blocking check returning `true` when the active UCWA session advertised
    /// `"videoBasedScreenSharing": "Enabled"` (SfB Server 2019/SE VbSS mode over `RTCASMCU`).
    pub fn is_vbss_enabled(&self) -> bool {
        self.vbss_enabled.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Returns `true` when the active UCWA session advertised `"videoBasedScreenSharing": "Enabled"`
    /// (SfB Server 2019/SE VbSS mode over `RTCASMCU`), or `false` for legacy RDP (`x-data`).
    pub async fn vbss_enabled(&self) -> bool {
        self.is_vbss_enabled()
    }

    /// Sends a raw SDP offer (such as a VbSS `applicationsharing-video` offer) to UCWA
    /// `addScreenSharing` / `addApplicationSharing`.
    pub async fn add_application_sharing_sdp(&self, sdp_offer: &str) -> Result<()> {
        let sess = self
            .session
            .read()
            .await
            .clone()
            .ok_or(SfbError::NotConnected)?;
        let as_url = sess
            .add_application_sharing_url
            .clone()
            .or_else(|| {
                sess.add_audio_video_url.as_ref().map(|u| {
                    u.replace("/audioVideoInvitations?", "/applicationSharingInvitations?")
                })
            })
            .ok_or_else(|| {
                SfbError::MediaNegotiation(
                    "addApplicationSharing endpoint not yet advertised by conference".into(),
                )
            })?;
        self.ucwa
            .add_application_sharing(&as_url, &sess.auth(), sdp_offer)
            .await
    }

    /// Fetches a participant's `participantApplicationSharing` resource (`.../participants/<id>/applicationSharing`)
    /// to discover their VbSS `sourceId` (MSI) for `[MS-RTP]` VSR requests on `RTCASMCU`.
    pub async fn fetch_participant_appsharing_msi(
        &self,
        participant_href: &str,
    ) -> Result<Option<u32>> {
        let (url, auth) = {
            let guard = self.session.read().await;
            let sess = guard.as_ref().ok_or(SfbError::NotConnected)?;
            let href = if participant_href.ends_with("/applicationSharing") {
                participant_href.to_string()
            } else {
                format!(
                    "{}/applicationSharing",
                    participant_href.trim_end_matches('/')
                )
            };
            let resolved = crate::ucwa::resolve_href(&sess.origin, &href).ok_or_else(|| {
                SfbError::Ucwa(format!(
                    "invalid participantApplicationSharing href: {href}"
                ))
            })?;
            (resolved, sess.auth())
        };
        let v = self.ucwa.fetch_resource(&url, &auth).await?;
        info!(%url, json = %v, "Fetched UCWA participantApplicationSharing resource");
        let msi = v
            .get("applicationSharingSourceId")
            .or_else(|| v.get("sourceId"))
            .or_else(|| v.get("videoSourceId"))
            .or_else(|| v.get("applicationSharingVideoSourceId"))
            .and_then(|s| {
                s.as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .or_else(|| s.as_str().and_then(|t| t.parse::<u32>().ok()))
            });
        Ok(msi)
    }

    /// Joins the conference's RDP `applicationSharing` modality as a `viewer`.
    /// The remote SDP answer arrives via `MeetingEvent::ApplicationSharingNegotiated`.
    pub async fn start_application_sharing(&self) -> Result<AppSharingOffer> {
        self.start_application_sharing_with_role(AppSharingRole::Viewer)
            .await
    }

    /// Joins or initiates the conference's RDP `applicationSharing` modality as either
    /// `Viewer` (receive remote screen) or `Sharer` (share local Wayland screen).
    pub async fn start_application_sharing_with_role(
        &self,
        role: AppSharingRole,
    ) -> Result<AppSharingOffer> {
        let sess = self
            .session
            .read()
            .await
            .clone()
            .ok_or(SfbError::NotConnected)?;
        let as_url = sess
            .add_application_sharing_url
            .clone()
            .or_else(|| {
                sess.add_audio_video_url.as_ref().map(|u| {
                    u.replace("/audioVideoInvitations?", "/applicationSharingInvitations?")
                })
            })
            .ok_or_else(|| {
                SfbError::MediaNegotiation(
                    "addApplicationSharing endpoint not yet advertised by conference".into(),
                )
            })?;

        let local_ip = detect_local_ipv4().unwrap_or_else(|| "127.0.0.1".to_string());
        // Discover our public reflexive IP via MRAS TURN so the SfB Edge server installs a
        // firewall/TURN permission for our real public NAT address on its tcp-pass relay port!
        let public_ip = if let Ok(mras) = self.fetch_media_relay_token().await {
            if let Ok(Ok(alloc)) = tokio::time::timeout(
                std::time::Duration::from_secs(3),
                crate::turn::allocate_mras_turn(&mras),
            )
            .await
            {
                let pub_ip = alloc.mapped_addr.map(|a| a.ip().to_string());
                info!(
                    ?pub_ip,
                    ?role,
                    "Discovered public srflx IP for applicationSharing ICE-TCP"
                );
                pub_ip
            } else {
                None
            }
        } else {
            None
        };
        let local_port: u16 = rand::rng().random_range(40000..60000);
        let ice_ufrag = random_ice_token(4);
        let ice_pwd = random_ice_token(24);
        let local_srtp_key = SrtpKeyMaterial::generate();

        let sdp_offer = build_application_sharing_sdp_offer(
            &local_ip,
            public_ip.as_deref(),
            local_port,
            &ice_ufrag,
            &ice_pwd,
            &local_srtp_key,
            0,
            None,
            None,
            role,
        );
        self.ucwa
            .add_application_sharing(&as_url, &sess.auth(), &sdp_offer)
            .await?;

        Ok(AppSharingOffer {
            local_ip,
            public_ip,
            local_port,
            ice_ufrag,
            ice_pwd,
            local_srtp_key,
            role,
        })
    }

    /// Terminates the active `applicationSharing` session (viewer or sharer).
    pub async fn stop_application_sharing(&self) -> Result<()> {
        let (stop_url, auth) = {
            let guard = self.session.read().await;
            let sess = guard.as_ref().ok_or(SfbError::NotConnected)?;
            let url = sess.stop_application_sharing_url.clone().ok_or_else(|| {
                SfbError::MediaNegotiation(
                    "applicationSharing terminate endpoint not currently available".into(),
                )
            })?;
            (url, sess.auth())
        };
        self.ucwa.stop_application_sharing(&stop_url, &auth).await
    }

    /// Sends the post-ICE-connect `applicationSharingSession/renegotiations` SDP offer
    /// (`a=connection:existing` + `a=remote-candidates`) so the SfB AppSharing MCU starts RDP.
    pub async fn renegotiate_application_sharing(
        &self,
        offer: &AppSharingOffer,
        remote_ip: &str,
        remote_port: u16,
        prflx_addr: Option<std::net::SocketAddr>,
        local_tcp_port: u16,
    ) -> Result<()> {
        let (reneg_url, auth) = {
            let guard = self.session.read().await;
            let sess = guard.as_ref().ok_or(SfbError::NotConnected)?;
            let url = sess.app_sharing_renegotiations_url.clone().ok_or_else(|| {
                SfbError::MediaNegotiation(
                    "applicationSharingSession renegotiations URL not yet discovered".into(),
                )
            })?;
            (url, sess.auth())
        };
        let prflx_ip = prflx_addr.map(|a| a.ip().to_string());
        let prflx = prflx_addr.map(|a| (prflx_ip.as_deref().unwrap(), a.port(), local_tcp_port));
        let sdp = build_application_sharing_sdp_offer(
            &offer.local_ip,
            offer.public_ip.as_deref(),
            offer.local_port,
            &offer.ice_ufrag,
            &offer.ice_pwd,
            &offer.local_srtp_key,
            1,
            Some((remote_ip, remote_port)),
            prflx,
            offer.role,
        );
        self.ucwa
            .renegotiate_application_sharing(&reneg_url, &auth, &sdp)
            .await
    }

    /// Negotiate an SDP offer for Audio, Video, or Screen Sharing.
    pub async fn negotiate_media(
        &self,
        modality: MediaModality,
        sdp_offer: String,
    ) -> Result<MediaNegotiationResponse> {
        let sess = self
            .session
            .read()
            .await
            .clone()
            .ok_or(SfbError::NotConnected)?;
        let media_url = sess.media_url.as_deref().ok_or_else(|| {
            SfbError::MediaNegotiation("media negotiation endpoint not available".into())
        })?;
        self.ucwa
            .negotiate_media(
                media_url,
                &sess.auth(),
                &MediaNegotiationRequest {
                    modality,
                    sdp_offer,
                },
            )
            .await
    }

    /// Leave the active meeting, delete the UCWA application, and stop event polling.
    /// Idempotent: calling `leave()` when already disconnected/left with no active session
    /// does not re-emit `MeetingState::Left`.
    pub async fn leave(&mut self) -> Result<()> {
        let had_poll = if let Some(handle) = self.poll_task.take() {
            handle.abort();
            true
        } else {
            false
        };
        let had_session = if let Some(sess) = self.session.write().await.take() {
            let _ = self
                .ucwa
                .delete_application(&sess.app_self_url, &sess.auth())
                .await;
            true
        } else {
            false
        };
        self.vbss_enabled
            .store(false, std::sync::atomic::Ordering::Release);
        self.participants.write().await.clear();
        let cur_state = self.state.read().await.clone();
        if had_poll
            || had_session
            || !matches!(cur_state, MeetingState::Left | MeetingState::Disconnected)
        {
            self.set_state(MeetingState::Left).await;
        }
        Ok(())
    }

    async fn set_state(&self, new_state: MeetingState) {
        *self.state.write().await = new_state.clone();
        let _ = self.events_tx.send(MeetingEvent::StateChanged(new_state));
    }
}

fn detect_local_ipv4() -> Option<String> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    match sock.local_addr().ok()? {
        std::net::SocketAddr::V4(v4) => Some(v4.ip().to_string()),
        std::net::SocketAddr::V6(_) => None,
    }
}

fn random_ice_token(len: usize) -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut rng = rand::rng();
    (0..len)
        .map(|_| ALPHABET[rng.random_range(0..ALPHABET.len())] as char)
        .collect()
}
