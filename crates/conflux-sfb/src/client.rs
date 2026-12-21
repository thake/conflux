use crate::conference::{MeetingEvent, MeetingState, Participant};
use crate::error::{Result, SfbError};
use crate::launcher::{JoinLauncherInfo, fetch_join_launcher};
use crate::media_negotiation::{
    AppSharingRole, MediaModality, MediaNegotiationRequest, MediaNegotiationResponse,
    MediaPolicies, MediaRelayAccessToken, SrtpKeyMaterial, build_application_sharing_sdp_offer,
};
use crate::meeting_url::MeetingUrl;
use crate::ucwa::{AnonymousSession, OAuthChallenge, UcwaClient};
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
    ) -> Result<(String, String)> {
        let sess = self
            .session
            .read()
            .await
            .clone()
            .ok_or(SfbError::NotConnected)?;
        let base = sess.app_self_url.trim_end_matches('/');
        let pid = participant_id.trim_start_matches('/');
        let url = if pid.starts_with("http://") || pid.starts_with("https://") {
            format!("{}/{action}", pid.trim_end_matches('/'))
        } else {
            format!("{base}/communication/conversations/participants/{pid}/{action}")
        };
        Ok((url, sess.access_token))
    }

    pub async fn mute_participant(&self, participant_id: &str, muted: bool) -> Result<()> {
        let action = if muted { "mute" } else { "unmute" };
        let (url, token) = self
            .resolve_ucwa_participant_action(participant_id, action)
            .await?;
        self.ucwa.post_organizer_action(&url, &token, action).await
    }

    pub async fn mute_all(&self) -> Result<()> {
        let sess = self
            .session
            .read()
            .await
            .clone()
            .ok_or(SfbError::NotConnected)?;
        let url = format!(
            "{}/communication/conversations/muteAll",
            sess.app_self_url.trim_end_matches('/')
        );
        self.ucwa
            .post_organizer_action(&url, &sess.access_token, "muteAll")
            .await
    }

    pub async fn admit_lobby_guest(&self, participant_id: &str, allow: bool) -> Result<()> {
        let action = if allow { "accept" } else { "reject" };
        let (url, token) = self
            .resolve_ucwa_participant_action(participant_id, action)
            .await?;
        self.ucwa.post_organizer_action(&url, &token, action).await
    }

    pub async fn eject_participant(&self, participant_id: &str) -> Result<()> {
        let (url, token) = self
            .resolve_ucwa_participant_action(participant_id, "eject")
            .await?;
        self.ucwa.post_organizer_action(&url, &token, "eject").await
    }

    pub async fn promote_participant(&self, participant_id: &str) -> Result<()> {
        let (url, token) = self
            .resolve_ucwa_participant_action(participant_id, "promote")
            .await?;
        self.ucwa
            .post_organizer_action(&url, &token, "promote")
            .await
    }
}

/// High-level asynchronous Skype for Business 2019 anonymous meeting client.
pub struct MeetingClient {
    http: Client,
    ucwa: UcwaClient,
    events_tx: broadcast::Sender<MeetingEvent>,
    state: Arc<RwLock<MeetingState>>,
    session: Arc<RwLock<Option<AnonymousSession>>>,
    participants: Arc<RwLock<Vec<Participant>>>,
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
        let http = Client::builder()
            .cookie_store(true)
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
            participants: Arc::new(RwLock::new(Vec::new())),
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
        let oauth_challenge = if let Some(ucwa_url) = launcher.ucwa_public_url.as_deref() {
            self.ucwa.discover_oauth_challenge(ucwa_url).await.ok()
        } else {
            None
        };
        Ok(ProbeReport {
            meeting_url,
            launcher,
            oauth_challenge,
        })
    }

    /// Join a Skype for Business 2019 meeting anonymously as a guest using the real UCWA 2.0 flow:
    /// 1. Fetch Join Launcher (`sb-data-*` / `escapedXML`)
    /// 2. Discover `MsRtcOAuth` `/WebTicket/oauthtoken` endpoint
    /// 3. Request anonymous Bearer token (`grant_type=urn:microsoft.rtc:anonmeeting`)
    /// 4. Create UCWA 2.0 application
    /// 5. Invoke `joinOnlineMeeting` & start UCWA event channel long-polling
    pub async fn join(&mut self, raw_url: &str, display_name: &str) -> Result<AnonymousSession> {
        self.set_state(MeetingState::Resolving).await;
        let meeting = MeetingUrl::parse(raw_url)?;
        let launcher = fetch_join_launcher(&self.http, &meeting).await?;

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

        let challenge = self.ucwa.discover_oauth_challenge(&ucwa_public_url).await?;
        info!(token_url = %challenge.token_url, "Discovered MsRtcOAuth anonymous token endpoint");

        let token = self
            .ucwa
            .request_anonymous_token(
                &challenge.token_url,
                &conference_uri,
                launcher.conference_key.as_deref(),
            )
            .await?;
        info!(identity = ?token.ms_rtc_identity, expires_in = token.expires_in, "Acquired anonymous Bearer token");

        let session = self
            .ucwa
            .create_application(&ucwa_public_url, &token, display_name)
            .await?;

        *self.session.write().await = Some(session.clone());
        self.start_event_loop(
            session.origin.clone(),
            session.events_url.clone(),
            session.access_token.clone(),
            session.display_name.clone(),
        );

        if let Some(join_url) = session.join_online_meeting_url.as_deref() {
            info!(%join_url, %conference_uri, "Invoking UCWA joinOnlineMeeting");
            self.ucwa
                .join_online_meeting(
                    join_url,
                    &session.access_token,
                    &conference_uri,
                    display_name,
                )
                .await?;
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
            && let Some(url) = s.set_is_typing_url
        {
            let _ = self.ucwa.send_is_typing(&url, &s.access_token).await;
        }
        Ok(())
    }

    /// Send a meeting chat message via UCWA `sendMessage`.
    pub async fn send_chat(&self, text: &str) -> Result<()> {
        let sess = self
            .session
            .read()
            .await
            .clone()
            .ok_or(SfbError::NotConnected)?;
        let send_url = sess.send_message_url.ok_or_else(|| {
            SfbError::Ucwa(
                "messaging sendMessage link not yet available for this conference".into(),
            )
        })?;
        self.ucwa
            .send_chat_plain(&send_url, &sess.access_token, text)
            .await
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
        let url = sess.media_relay_token_url.ok_or_else(|| {
            SfbError::MediaNegotiation("mediaRelayAccessToken link not advertised by server".into())
        })?;
        self.ucwa
            .fetch_media_relay_token(&url, &sess.access_token)
            .await
    }

    /// Fetch UCWA `mediaPolicies` for this active session.
    pub async fn fetch_media_policies(&self) -> Result<MediaPolicies> {
        let sess = self
            .session
            .read()
            .await
            .clone()
            .ok_or(SfbError::NotConnected)?;
        let url = sess.media_policies_url.ok_or_else(|| {
            SfbError::MediaNegotiation("mediaPolicies link not advertised by server".into())
        })?;
        self.ucwa
            .fetch_media_policies(&url, &sess.access_token)
            .await
    }

    /// Sends a mid-call SDP renegotiation offer (`audioVideoSession/renegotiations`) to toggle
    /// outbound video (`a=sendrecv` <-> `a=recvonly`) cleanly without freezing remote participants.
    pub async fn renegotiate_audio_video(&self, sdp_offer: &str) -> Result<()> {
        let (reneg_url, token) = {
            let guard = self.session.read().await;
            let sess = guard.as_ref().ok_or(SfbError::NotConnected)?;
            let url = sess.renegotiations_url.clone().ok_or_else(|| {
                SfbError::MediaNegotiation(
                    "audioVideoSession renegotiations URL not yet discovered".into(),
                )
            })?;
            (url, sess.access_token.clone())
        };
        self.ucwa
            .renegotiate_audio_video(&reneg_url, &token, sdp_offer)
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
        let av_url = sess.add_audio_video_url.ok_or_else(|| {
            SfbError::MediaNegotiation(
                "addAudioVideo endpoint not yet advertised by conference".into(),
            )
        })?;
        self.ucwa
            .add_audio_video(&av_url, &sess.access_token, sdp_offer)
            .await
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
            .add_application_sharing(&as_url, &sess.access_token, &sdp_offer)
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
        let (stop_url, token) = {
            let guard = self.session.read().await;
            let sess = guard.as_ref().ok_or(SfbError::NotConnected)?;
            let url = sess.stop_application_sharing_url.clone().ok_or_else(|| {
                SfbError::MediaNegotiation(
                    "applicationSharing terminate endpoint not currently available".into(),
                )
            })?;
            (url, sess.access_token.clone())
        };
        self.ucwa.stop_application_sharing(&stop_url, &token).await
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
        let (reneg_url, token) = {
            let guard = self.session.read().await;
            let sess = guard.as_ref().ok_or(SfbError::NotConnected)?;
            let url = sess.app_sharing_renegotiations_url.clone().ok_or_else(|| {
                SfbError::MediaNegotiation(
                    "applicationSharingSession renegotiations URL not yet discovered".into(),
                )
            })?;
            (url, sess.access_token.clone())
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
            .renegotiate_application_sharing(&reneg_url, &token, &sdp)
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
        let media_url = sess.media_url.ok_or_else(|| {
            SfbError::MediaNegotiation("media negotiation endpoint not available".into())
        })?;
        self.ucwa
            .negotiate_media(
                &media_url,
                &sess.access_token,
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
                .delete_application(&sess.app_self_url, &sess.access_token)
                .await;
            true
        } else {
            false
        };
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

    fn start_event_loop(
        &mut self,
        origin: String,
        mut next_url: String,
        token: String,
        display_name: String,
    ) {
        if let Some(handle) = self.poll_task.take() {
            handle.abort();
        }
        let ucwa = self.ucwa.clone();
        let events_tx = self.events_tx.clone();
        let state = Arc::clone(&self.state);
        let session = Arc::clone(&self.session);
        let participants = Arc::clone(&self.participants);

        self.poll_task = Some(tokio::spawn(async move {
            let mut messaging_requested = false;
            let mut consecutive_errors: u32 = 0;
            loop {
                match ucwa
                    .poll_events(&origin, &next_url, &token, &display_name)
                    .await
                {
                    Ok(batch) => {
                        if consecutive_errors > 0 {
                            info!(
                                prior_errors = consecutive_errors,
                                "UCWA event stream recovered"
                            );
                            consecutive_errors = 0;
                            let current = state.read().await.clone();
                            match current {
                                MeetingState::Connected => {
                                    let _ = events_tx
                                        .send(MeetingEvent::StateChanged(MeetingState::Connected));
                                }
                                MeetingState::InLobby { message } => {
                                    let _ = events_tx.send(MeetingEvent::StateChanged(
                                        MeetingState::InLobby { message },
                                    ));
                                }
                                _ => {}
                            }
                        }
                        next_url = batch.next_events_url;

                        if let Some(avs_url) = batch.discovered_audio_video_session_url
                            && let Ok(avs_json) = ucwa.fetch_resource(&avs_url, &token).await
                        {
                            info!(
                                state =
                                    avs_json.get("state").and_then(|v| v.as_str()).unwrap_or(""),
                                "Fetched UCWA audioVideoSession resource"
                            );
                            if let Some(href) = avs_json
                                .pointer("/_links/renegotiations/href")
                                .and_then(|v| v.as_str())
                                && let Some(full) = crate::ucwa::resolve_href(&origin, href)
                            {
                                let mut guard = session.write().await;
                                if let Some(sess) = guard.as_mut() {
                                    sess.renegotiations_url = Some(full.clone());
                                    info!(renegotiations_url = %full, "Conference renegotiations endpoint ready");
                                }
                            }
                        }

                        if let Some(add_msg_url) = batch.discovered_add_messaging_url
                            && !messaging_requested
                        {
                            messaging_requested = true;
                            if let Err(e) = ucwa.add_messaging(&add_msg_url, &token).await {
                                warn!(error = %e, "addMessaging request failed");
                            }
                        }

                        if let Some(as_url) = batch.discovered_application_sharing_url {
                            let need_fetch = {
                                let guard = session.read().await;
                                guard
                                    .as_ref()
                                    .map(|s| s.add_application_sharing_url.is_none())
                                    .unwrap_or(false)
                            };
                            if need_fetch
                                && let Ok(as_json) = ucwa.fetch_resource(&as_url, &token).await
                                && let Some(href) = as_json
                                    .pointer("/_links/addScreenViewing/href")
                                    .or_else(|| {
                                        as_json.pointer("/_links/addApplicationSharing/href")
                                    })
                                    .and_then(|v| v.as_str())
                                && let Some(full) = crate::ucwa::resolve_href(&origin, href)
                            {
                                let mut guard = session.write().await;
                                if let Some(sess) = guard.as_mut() {
                                    sess.add_application_sharing_url = Some(full.clone());
                                    info!(add_application_sharing_url = %full, "Conference addApplicationSharing endpoint ready");
                                }
                            }
                        }

                        if let Some(ass_url) = batch.discovered_application_sharing_session_url
                            && let Ok(ass_json) = ucwa.fetch_resource(&ass_url, &token).await
                        {
                            info!(
                                state =
                                    ass_json.get("state").and_then(|v| v.as_str()).unwrap_or(""),
                                "Fetched UCWA applicationSharingSession resource"
                            );
                            if let Some(href) = ass_json
                                .pointer("/_links/renegotiations/href")
                                .and_then(|v| v.as_str())
                                && let Some(full) = crate::ucwa::resolve_href(&origin, href)
                            {
                                let mut guard = session.write().await;
                                if let Some(sess) = guard.as_mut() {
                                    sess.app_sharing_renegotiations_url = Some(full.clone());
                                    info!(app_sharing_renegotiations_url = %full, "Conference applicationSharing renegotiations endpoint ready");
                                }
                            }
                        }

                        if batch.discovered_send_message_url.is_some()
                            || batch.discovered_set_is_typing_url.is_some()
                            || batch.discovered_media_url.is_some()
                            || batch.discovered_add_audio_video_url.is_some()
                            || batch.discovered_add_application_sharing_url.is_some()
                            || batch.discovered_stop_application_sharing_url.is_some()
                        {
                            let mut s = session.write().await;
                            if let Some(active) = s.as_mut() {
                                if let Some(sm) = batch.discovered_send_message_url {
                                    info!(send_message_url = %sm, "Meeting chat sendMessage endpoint ready");
                                    active.send_message_url = Some(sm);
                                }
                                if let Some(sit) = batch.discovered_set_is_typing_url {
                                    active.set_is_typing_url = Some(sit);
                                }
                                if let Some(mu) = batch.discovered_media_url {
                                    active.media_url = Some(mu);
                                }
                                if let Some(aav) = batch.discovered_add_audio_video_url {
                                    info!(add_audio_video_url = %aav, "Conference addAudioVideo endpoint ready");
                                    active.add_audio_video_url = Some(aav);
                                }
                                if let Some(aas) = batch.discovered_add_application_sharing_url {
                                    info!(add_application_sharing_url = %aas, "Conference addApplicationSharing endpoint ready");
                                    active.add_application_sharing_url = Some(aas);
                                }
                                if let Some(stop_as) = batch.discovered_stop_application_sharing_url
                                {
                                    active.stop_application_sharing_url = Some(stop_as);
                                }
                            }
                        }

                        for ev in batch.events {
                            match &ev {
                                MeetingEvent::StateChanged(st) => {
                                    *state.write().await = st.clone();
                                    let is_denied = matches!(st, MeetingState::Denied { .. });
                                    let _ = events_tx.send(ev);
                                    if is_denied {
                                        return;
                                    }
                                }
                                MeetingEvent::ParticipantJoined(p) => {
                                    let mut guard = participants.write().await;
                                    if !guard.iter().any(|x| x.id == p.id) {
                                        guard.push(p.clone());
                                    }
                                    let _ = events_tx.send(ev);
                                }
                                MeetingEvent::ParticipantUpdated(p) => {
                                    let mut guard = participants.write().await;
                                    if let Some(existing) = guard.iter_mut().find(|x| x.id == p.id)
                                    {
                                        *existing = p.clone();
                                    } else {
                                        guard.push(p.clone());
                                    }
                                    let _ = events_tx.send(ev);
                                }
                                MeetingEvent::ParticipantVideoChanged {
                                    participant_id,
                                    display_name,
                                    video_msi,
                                    active,
                                } => {
                                    let pid = participant_id.clone();
                                    let existing_name = {
                                        let mut guard = participants.write().await;
                                        if let Some(existing) =
                                            guard.iter_mut().find(|x| x.id == pid)
                                        {
                                            existing.video_active = *active;
                                            if video_msi.is_some() {
                                                existing.video_msi = *video_msi;
                                            }
                                            Some(existing.display_name.clone())
                                        } else {
                                            None
                                        }
                                    };
                                    if video_msi.is_none() && pid.starts_with('/') {
                                        let href = if pid.ends_with("/video") {
                                            pid.clone()
                                        } else {
                                            format!("{pid}/video")
                                        };
                                        if let Some(url) = crate::ucwa::resolve_href(&origin, &href)
                                        {
                                            let ucwa_c = ucwa.clone();
                                            let tok = token.clone();
                                            let tx_c = events_tx.clone();
                                            let parts_c = Arc::clone(&participants);
                                            let fallback_name =
                                                display_name.clone().or(existing_name);
                                            tokio::spawn(async move {
                                                if let Ok(v) =
                                                    ucwa_c.fetch_resource(&url, &tok).await
                                                {
                                                    let msi = v
                                                        .get("sourceId")
                                                        .or_else(|| v.get("videoSourceId"))
                                                        .and_then(|s| {
                                                            s.as_u64()
                                                                .and_then(|n| u32::try_from(n).ok())
                                                                .or_else(|| {
                                                                    s.as_str().and_then(|t| {
                                                                        t.parse::<u32>().ok()
                                                                    })
                                                                })
                                                        });
                                                    let dir = v
                                                        .get("videoDirection")
                                                        .or_else(|| v.get("direction"))
                                                        .and_then(|s| s.as_str())
                                                        .unwrap_or("");
                                                    let is_active = dir
                                                        .eq_ignore_ascii_case("SendOnly")
                                                        || dir.eq_ignore_ascii_case("SendReceive")
                                                        || (dir.is_empty() && msi.is_some());
                                                    let title = v
                                                        .pointer("/_links/participant/title")
                                                        .and_then(|s| s.as_str())
                                                        .map(str::to_string)
                                                        .or(fallback_name);
                                                    info!(%url, ?msi, %dir, ?title, body = %v, "Fetched UCWA participantVideo resource");
                                                    if let Some(msi_val) = msi {
                                                        if let Some(p) = parts_c
                                                            .write()
                                                            .await
                                                            .iter_mut()
                                                            .find(|x| x.id == pid)
                                                        {
                                                            p.video_msi = Some(msi_val);
                                                            p.video_active = is_active;
                                                        }
                                                        let _ = tx_c.send(
                                                            MeetingEvent::ParticipantVideoChanged {
                                                                participant_id: pid,
                                                                display_name: title,
                                                                video_msi: Some(msi_val),
                                                                active: is_active,
                                                            },
                                                        );
                                                    }
                                                }
                                            });
                                        }
                                    }
                                    let _ = events_tx.send(ev);
                                }
                                MeetingEvent::ParticipantLeft { participant_id } => {
                                    participants
                                        .write()
                                        .await
                                        .retain(|p| p.id != *participant_id);
                                    let _ = events_tx.send(ev);
                                }
                                _ => {
                                    let _ = events_tx.send(ev);
                                }
                            }
                        }
                    }
                    Err(e) => {
                        consecutive_errors = consecutive_errors.saturating_add(1);
                        let msg = e.to_string();
                        let fatal_session = msg.contains("401") || msg.contains("404");
                        warn!(
                            error = %msg,
                            attempt = consecutive_errors,
                            fatal_session,
                            "UCWA event poll error"
                        );
                        const MAX_UCWA_POLL_RETRIES: u32 = 15;
                        if fatal_session || consecutive_errors >= MAX_UCWA_POLL_RETRIES {
                            *state.write().await = MeetingState::Disconnected;
                            let _ = events_tx
                                .send(MeetingEvent::Error(format!("Connection lost: {msg}")));
                            let _ = events_tx
                                .send(MeetingEvent::StateChanged(MeetingState::Disconnected));
                            break;
                        }
                        let _ = events_tx.send(MeetingEvent::Error(format!(
                            "Reconnecting ({consecutive_errors}/{MAX_UCWA_POLL_RETRIES}): {msg}"
                        )));
                        let backoff_secs = match consecutive_errors {
                            1 => 1,
                            2 => 2,
                            3 => 3,
                            4 => 4,
                            _ => 5,
                        };
                        tokio::time::sleep(std::time::Duration::from_secs(backoff_secs)).await;
                    }
                }
            }
        }));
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

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn organizer_moderation_handle_posts_expected_ucwa_actions() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen_paths = Arc::new(tokio::sync::Mutex::new(Vec::<String>::new()));
        let seen_bg = Arc::clone(&seen_paths);
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let seen = Arc::clone(&seen_bg);
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    if let Some(first) = req.lines().next() {
                        seen.lock().await.push(first.to_string());
                    }
                    let resp =
                        "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let client = MeetingClient::new().unwrap();
        *client.session.write().await = Some(AnonymousSession {
            origin: format!("http://127.0.0.1:{port}"),
            app_self_url: format!("http://127.0.0.1:{port}/ucwa/oauth/v1/applications/1"),
            events_url: format!("http://127.0.0.1:{port}/ucwa/events"),
            join_online_meeting_url: None,
            send_message_url: None,
            set_is_typing_url: None,
            media_url: None,
            media_relay_token_url: None,
            media_policies_url: None,
            renegotiations_url: None,
            add_application_sharing_url: None,
            app_sharing_renegotiations_url: None,
            stop_application_sharing_url: None,
            add_audio_video_url: None,
            expires_in_secs: 3600,
            self_identity: None,
            access_token: "test-bearer".into(),
            display_name: "Organizer".into(),
        });

        let handle = client.moderation_handle();
        handle.mute_participant("p1", true).await.unwrap();
        handle.mute_participant("p1", false).await.unwrap();
        handle.mute_all().await.unwrap();
        handle.admit_lobby_guest("g2", true).await.unwrap();
        handle.admit_lobby_guest("g3", false).await.unwrap();
        handle.eject_participant("p4").await.unwrap();
        handle.promote_participant("p5").await.unwrap();

        let paths = seen_paths.lock().await.clone();
        assert_eq!(paths.len(), 7);
        assert!(paths.iter().any(|p| p.contains("participants/p1/mute ")));
        assert!(paths.iter().any(|p| p.contains("participants/p1/unmute ")));
        assert!(paths.iter().any(|p| p.contains("conversations/muteAll ")));
        assert!(paths.iter().any(|p| p.contains("participants/g2/accept ")));
        assert!(paths.iter().any(|p| p.contains("participants/g3/reject ")));
        assert!(paths.iter().any(|p| p.contains("participants/p4/eject ")));
        assert!(paths.iter().any(|p| p.contains("participants/p5/promote ")));
        server.abort();
    }
}
