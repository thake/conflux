//! Skype for Business Server 2019 adapter implementing [`MeetingProvider`] and [`MeetingBackend`].

use crate::{
    MeetingClient, MeetingEvent, MeetingState, MeetingUrl, ParticipantRole, SfbModerationHandle,
};
use async_trait::async_trait;
use conflux_core::protocol::{
    BackendProbeReport, Capabilities, ConferenceChatMessage, ConferenceEvent,
    ConferenceParticipant, ConferenceRole, ConferenceState, CoreError, CoreResult, MeetingBackend,
    MeetingProvider, ModeratorController,
};
use std::sync::Arc;
use tokio::sync::broadcast;

pub fn sfb_capabilities() -> Capabilities {
    sfb_capabilities_for_role(false)
}

pub fn sfb_capabilities_for_role(is_moderator: bool) -> Capabilities {
    Capabilities {
        audio: true,
        video: true,
        screenshare: true,
        share_screen_audio: true,
        chat: true,
        private_chat: false,
        typing_indicator: true,
        breakout_rooms: false,
        breakout_control: false,
        breakout_duration: false,
        breakout_free_join: false,
        breakout_broadcast: false,
        presentation_view: false,
        whiteboard_draw: false,
        raise_hand: false,
        reactions: false,
        reaction_palette: conflux_core::protocol::ReactionPalette::None,
        polls: false,
        poll_control: false,
        poll_publish: false,
        poll_cancel: false,
        moderator_controls: is_moderator,
        assign_presenter: is_moderator,
    }
}

pub struct SfbProvider;

impl MeetingProvider for SfbProvider {
    fn protocol_id(&self) -> &'static str {
        "sfb"
    }

    fn display_name(&self) -> &'static str {
        "Skype for Business 2019"
    }

    fn initial_badge(&self) -> &'static str {
        "SfB 2019 · SRTP"
    }

    fn owns_custom_scheme(&self, raw_url: &str) -> bool {
        let lower = raw_url.trim().to_ascii_lowercase();
        lower.starts_with("lync15:")
            || lower.starts_with("lync15classic:")
            || lower.starts_with("lync:")
            || lower.starts_with("sfb:")
            || lower.starts_with("conf:")
    }

    fn unwrap_url_for_host_key(&self, raw_url: &str) -> Option<String> {
        let mut s = raw_url.trim();
        let lower_prefix = s.to_ascii_lowercase();
        let stripped = lower_prefix
            .strip_prefix("lync15classic:")
            .or_else(|| lower_prefix.strip_prefix("lync15:"))
            .or_else(|| lower_prefix.strip_prefix("lync:"))
            .or_else(|| lower_prefix.strip_prefix("sfb:"))
            .or_else(|| lower_prefix.strip_prefix("conf:"))?;
        s = &s[s.len() - stripped.len()..];
        if let Some((prefix, query)) = s.split_once('?')
            && prefix
                .trim()
                .trim_start_matches('/')
                .eq_ignore_ascii_case("confjoin")
        {
            return query.split('&').find_map(|pair| {
                let (k, v) = pair.split_once('=')?;
                if percent_decode_lossy(k).eq_ignore_ascii_case("url") {
                    let decoded = percent_decode_lossy(v);
                    let trimmed = decoded.trim();
                    (!trimmed.is_empty()).then(|| trimmed.to_string())
                } else {
                    None
                }
            });
        }
        if s.starts_with("//") {
            return Some(format!("https:{s}"));
        }
        let trimmed = s.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }

    fn capabilities(&self) -> Capabilities {
        sfb_capabilities()
    }

    fn matches_url(&self, url: &str) -> u8 {
        let lower = url.trim().to_ascii_lowercase();
        if lower.starts_with("lync15:")
            || lower.starts_with("lync15classic:")
            || lower.starts_with("lync://")
            || lower.starts_with("sfb://")
            || lower.starts_with("sfb:")
            || lower.starts_with("conf:")
        {
            return 100;
        }
        // Avoid claiming BigBlueButton, LiveKit, Cisco Meeting Server, Jitsi, or Matrix URLs
        if lower.contains("/html5client")
            || lower.contains("/bigbluebutton/")
            || lower.contains("sessiontoken=")
            || lower.contains("/b/")
            || lower.contains("/rooms/")
            || lower.contains("/invited.sf")
            || lower.contains("/meeting/")
            || lower.contains("access_token=")
            || lower.ends_with("/rtc")
            || lower.contains("livekit")
            || lower.contains("meet.jit.si")
            || lower.contains(".jit.si")
            || lower.contains("/xmpp-websocket")
            || lower.contains("call.element.io")
            || lower.contains("/_matrix/")
            || lower.contains("/room/")
            || lower.contains("#/room/")
        {
            return 0;
        }
        if let Ok(parsed) = MeetingUrl::parse(url) {
            let host_lower = parsed.host.to_ascii_lowercase();
            if host_lower.contains("meet.")
                || host_lower.contains("lync")
                || host_lower.contains("sfb")
                || lower.contains("?sl=")
                || lower.contains("&sl=")
                || lower.contains("/meet/")
            {
                return 80;
            }
            // Local loopback mock SfB URLs (`http://127.0.0.1:<port>/<organizer>/<meetingId>`, `http://[::1]:<port>/...`)
            if conflux_common::is_loopback_host(&parsed.host) && parsed.meeting_id.is_some() {
                return 45;
            }
        }
        0
    }

    fn create_backend(&self) -> CoreResult<Box<dyn MeetingBackend>> {
        Ok(Box::new(SfbBackend::new()?))
    }
}

struct SfbModeratorAdapter {
    handle: SfbModerationHandle,
}

#[async_trait]
impl ModeratorController for SfbModeratorAdapter {
    async fn mute_participant(&self, user_id: &str, muted: bool) -> CoreResult<()> {
        self.handle
            .mute_participant(user_id, muted)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn mute_all(&self, _except_presenters: bool) -> CoreResult<()> {
        self.handle
            .mute_all()
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn admit_guest(&self, user_id: &str, allow: bool) -> CoreResult<()> {
        self.handle
            .admit_lobby_guest(user_id, allow)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn kick_participant(&self, user_id: &str) -> CoreResult<()> {
        self.handle
            .eject_participant(user_id)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn assign_presenter(&self, user_id: &str) -> CoreResult<()> {
        self.handle
            .promote_participant(user_id)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }
}

pub struct SfbBackend {
    client: Arc<tokio::sync::RwLock<MeetingClient>>,
    moderation_handle: SfbModerationHandle,
    caps: Arc<std::sync::Mutex<Capabilities>>,
    events_tx: broadcast::Sender<ConferenceEvent>,
    bridge_task: tokio::task::JoinHandle<()>,
    #[cfg(feature = "media")]
    native_media: Arc<crate::native_media::SfbNativeMediaSession>,
}

impl SfbBackend {
    pub fn new() -> CoreResult<Self> {
        let client = MeetingClient::new().map_err(|e| CoreError::Protocol(e.to_string()))?;
        let mut sfb_rx = client.subscribe();
        #[cfg(feature = "media")]
        let native_sfb_rx = client.subscribe();
        let moderation_handle = client.moderation_handle();
        let client = Arc::new(tokio::sync::RwLock::new(client));
        #[cfg(feature = "media")]
        let native_media =
            crate::native_media::SfbNativeMediaSession::new(Arc::clone(&client), native_sfb_rx);
        let client_bg = Arc::clone(&client);
        let caps = Arc::new(std::sync::Mutex::new(sfb_capabilities()));
        let caps_bg = Arc::clone(&caps);
        let (events_tx, _) = broadcast::channel(256);
        let tx = events_tx.clone();
        let bridge_task = tokio::spawn(async move {
            let mut last_mod = false;
            loop {
                match sfb_rx.recv().await {
                    Ok(MeetingEvent::LocalParticipantUpdated {
                        participant_id,
                        role,
                    }) => {
                        let _ = tx.send(ConferenceEvent::SelfParticipantId(participant_id));
                        let is_mod = matches!(
                            role,
                            ParticipantRole::Organizer | ParticipantRole::Presenter
                        );
                        if is_mod != last_mod {
                            last_mod = is_mod;
                            let next_caps = sfb_capabilities_for_role(is_mod);
                            if let Ok(mut g) = caps_bg.lock() {
                                *g = next_caps;
                            }
                            let _ = tx.send(ConferenceEvent::CapabilitiesChanged(next_caps));
                        }
                    }
                    Ok(MeetingEvent::ScreenShareStarted {
                        presenter_id,
                        presenter_name,
                    }) => {
                        // On VbSS-enabled SfB 2019/SE servers, suppress synthetic `"presenter"`
                        // events from `conversation.activeModalities` and wait for the
                        // authoritative `rel="applicationSharer"` event carrying the participant URI.
                        let vbss_enabled = client_bg
                            .try_read()
                            .ok()
                            .is_some_and(|c| c.is_vbss_enabled());
                        if vbss_enabled && !presenter_id.starts_with('/') {
                            continue;
                        }
                        let _ = tx.send(ConferenceEvent::ScreenShareStarted {
                            presenter_id,
                            presenter_name,
                        });
                    }
                    Ok(ev) => {
                        if let Some(mapped) = map_sfb_event(ev) {
                            let _ = tx.send(mapped);
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, "SfB backend event bridge lagged");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });
        Ok(Self {
            client,
            moderation_handle,
            caps,
            events_tx,
            bridge_task,
            #[cfg(feature = "media")]
            native_media,
        })
    }
}

impl Drop for SfbBackend {
    fn drop(&mut self) {
        self.bridge_task.abort();
    }
}

fn map_sfb_event(ev: MeetingEvent) -> Option<ConferenceEvent> {
    match ev {
        MeetingEvent::StateChanged(s) => Some(ConferenceEvent::StateChanged(match s {
            MeetingState::Disconnected => ConferenceState::Idle,
            MeetingState::Resolving | MeetingState::Joining => ConferenceState::Connecting,
            MeetingState::InLobby { .. } => ConferenceState::InLobby,
            MeetingState::Connected => ConferenceState::Connected,
            MeetingState::Denied { reason } => ConferenceState::Denied { reason },
            MeetingState::Left => ConferenceState::Left,
        })),
        MeetingEvent::ParticipantJoined(p) => {
            Some(ConferenceEvent::ParticipantJoined(ConferenceParticipant {
                id: p.id,
                display_name: p.display_name,
                role: match p.role {
                    ParticipantRole::Organizer => ConferenceRole::Organizer,
                    ParticipantRole::Presenter => ConferenceRole::Presenter,
                    ParticipantRole::Attendee => ConferenceRole::Attendee,
                    ParticipantRole::Guest => ConferenceRole::Guest,
                },
                in_lobby: p.in_lobby,
                audio_muted: p.audio_muted,
                video_active: p.video_active,
                screen_sharing: p.screen_sharing,
                hand_raised: false,
                reaction_emoji: None,
            }))
        }
        MeetingEvent::ParticipantUpdated(p) => {
            Some(ConferenceEvent::ParticipantUpdated(ConferenceParticipant {
                id: p.id,
                display_name: p.display_name,
                role: match p.role {
                    ParticipantRole::Organizer => ConferenceRole::Organizer,
                    ParticipantRole::Presenter => ConferenceRole::Presenter,
                    ParticipantRole::Attendee => ConferenceRole::Attendee,
                    ParticipantRole::Guest => ConferenceRole::Guest,
                },
                in_lobby: p.in_lobby,
                audio_muted: p.audio_muted,
                video_active: p.video_active,
                screen_sharing: p.screen_sharing,
                hand_raised: false,
                reaction_emoji: None,
            }))
        }
        MeetingEvent::ParticipantLeft { participant_id } => {
            Some(ConferenceEvent::ParticipantLeft { id: participant_id })
        }
        MeetingEvent::LocalParticipantUpdated { .. } => None,
        MeetingEvent::ChatReceived(m) => {
            Some(ConferenceEvent::ChatReceived(ConferenceChatMessage {
                id: m.id,
                sender_id: m.sender_id,
                sender_name: m.sender_name,
                text: m.text,
                timestamp: m.timestamp,
                is_self: m.is_self,
                recipient_id: None,
                recipient_name: None,
            }))
        }
        MeetingEvent::TypingStatus {
            participant_name,
            is_typing,
        } => Some(ConferenceEvent::TypingStatus {
            participant_name,
            is_typing,
        }),
        MeetingEvent::ScreenShareStarted {
            presenter_id,
            presenter_name,
        } => Some(ConferenceEvent::ScreenShareStarted {
            presenter_id,
            presenter_name,
        }),
        MeetingEvent::ScreenShareStopped { presenter_id } => {
            Some(ConferenceEvent::ScreenShareStopped { presenter_id })
        }
        MeetingEvent::ScreenShareFailed { reason } => {
            Some(ConferenceEvent::ScreenShareFailed { reason })
        }
        MeetingEvent::LocalAudioMuted(muted) => Some(ConferenceEvent::LocalAudioMuted(muted)),
        MeetingEvent::ParticipantVideoChanged {
            participant_id,
            display_name,
            video_msi,
            active,
        } => Some(ConferenceEvent::ParticipantVideoChanged {
            participant_id,
            display_name,
            video_msi,
            active,
        }),
        MeetingEvent::AudioVideoNegotiated { sdp_answer } => {
            Some(ConferenceEvent::AudioVideoNegotiated { sdp_answer })
        }
        MeetingEvent::ApplicationSharingNegotiated { sdp_answer } => {
            Some(ConferenceEvent::ApplicationSharingNegotiated { sdp_answer })
        }
        MeetingEvent::Error(e) => Some(ConferenceEvent::Error(e)),
        _ => None,
    }
}

#[async_trait]
impl MeetingBackend for SfbBackend {
    fn protocol_id(&self) -> &'static str {
        "sfb"
    }

    fn display_name(&self) -> &'static str {
        "Skype for Business 2019"
    }

    fn capabilities(&self) -> Capabilities {
        self.caps
            .lock()
            .map(|g| *g)
            .unwrap_or_else(|_| sfb_capabilities())
    }

    fn subscribe(&self) -> broadcast::Receiver<ConferenceEvent> {
        self.events_tx.subscribe()
    }

    async fn probe(&self, url: &str) -> CoreResult<BackendProbeReport> {
        let report = self
            .client
            .read()
            .await
            .probe(url)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))?;
        let host = report
            .launcher
            .server_fqdn
            .clone()
            .unwrap_or_else(|| report.meeting_url.host.clone());
        let build = report.launcher.server_build.as_deref().unwrap_or("unknown");
        let oauth = report
            .oauth_challenge
            .as_ref()
            .map(|o| format!(" | OAuth={}", o.grant_type))
            .unwrap_or_default();
        let summary = format!(
            "SfB 2019 {} ({}) | valid={} | LWA={} | organizer={}{oauth}",
            host,
            build,
            report.launcher.valid_meeting,
            report.launcher.is_lwa_enabled,
            report.meeting_url.organizer,
        );
        Ok(BackendProbeReport {
            protocol_id: "sfb".into(),
            protocol_name: "Skype for Business 2019".into(),
            normalized_url: conflux_core::protocol::redact_url_secrets(&report.meeting_url.raw),
            server_host: host,
            summary,
            capabilities: sfb_capabilities(),
        })
    }

    async fn join(&mut self, url: &str, display_name: &str) -> CoreResult<()> {
        self.client
            .write()
            .await
            .join(url, display_name)
            .await
            .map_err(|e| CoreError::Auth(e.to_string()))?;
        Ok(())
    }

    async fn send_chat(&self, text: &str) -> CoreResult<()> {
        self.client
            .read()
            .await
            .send_chat(text)
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn send_typing(&self) -> CoreResult<()> {
        self.client
            .read()
            .await
            .send_typing_indicator()
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    async fn participants(&self) -> Vec<ConferenceParticipant> {
        self.client
            .read()
            .await
            .participants()
            .await
            .into_iter()
            .map(|p| ConferenceParticipant {
                id: p.id,
                display_name: p.display_name,
                role: match p.role {
                    ParticipantRole::Organizer => ConferenceRole::Organizer,
                    ParticipantRole::Presenter => ConferenceRole::Presenter,
                    ParticipantRole::Attendee => ConferenceRole::Attendee,
                    ParticipantRole::Guest => ConferenceRole::Guest,
                },
                in_lobby: p.in_lobby,
                audio_muted: p.audio_muted,
                video_active: p.video_active,
                screen_sharing: p.screen_sharing,
                hand_raised: false,
                reaction_emoji: None,
            })
            .collect()
    }

    async fn leave(&mut self) -> CoreResult<()> {
        self.client
            .write()
            .await
            .leave()
            .await
            .map_err(|e| CoreError::Protocol(e.to_string()))
    }

    fn moderation(&self) -> Option<Arc<dyn ModeratorController>> {
        Some(Arc::new(SfbModeratorAdapter {
            handle: self.moderation_handle.clone(),
        }))
    }

    #[cfg(feature = "media")]
    fn native_media_controller(&self) -> Option<Box<dyn std::any::Any + Send + Sync>> {
        Some(Box::new(conflux_media::NativeMediaController::new(
            Arc::clone(&self.native_media) as Arc<dyn conflux_media::NativeMediaSession>,
        )))
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
}

impl SfbBackend {
    /// Returns the underlying SfB `MeetingClient` handle for native SRTP/VbSS/RDP media bridges.
    pub fn sfb_client(&self) -> Arc<tokio::sync::RwLock<MeetingClient>> {
        Arc::clone(&self.client)
    }
}

/// Extracts the underlying SfB [`MeetingClient`] if `backend` is a [`SfbBackend`].
pub fn sfb_client_from_backend(
    backend: &dyn MeetingBackend,
) -> Option<Arc<tokio::sync::RwLock<MeetingClient>>> {
    backend
        .as_any()
        .and_then(|a| a.downcast_ref::<SfbBackend>())
        .map(SfbBackend::sfb_client)
}

fn percent_decode_lossy(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use conflux_core::ProtocolRegistry;

    #[test]
    fn sfb_provider_unwraps_sfb_and_lync_double_slash_urls_for_host_key() {
        let mut reg = ProtocolRegistry::new();
        reg.register(Box::new(SfbProvider));

        assert_eq!(
            reg.extract_host_key("sfb://meet.example.com/alice/1234")
                .as_deref(),
            Some("meet.example.com")
        );
        assert_eq!(
            reg.extract_host_key("LYNC://meet.example.com:8443/alice/1234")
                .as_deref(),
            Some("meet.example.com:8443")
        );
        assert_eq!(
            SfbProvider.unwrap_url_for_host_key("lync15:confjoin?url="),
            None
        );
        assert_eq!(
            SfbProvider.unwrap_url_for_host_key("lync15:confjoin?url=%20%20"),
            None
        );
    }

    #[test]
    fn sfb_provider_matches_url_excludes_jitsi_matrix_livekit_and_supports_ipv6_loopback() {
        let p = SfbProvider;
        assert_eq!(
            p.matches_url("https://meet.livekit.io/rooms/standup?token=xyz"),
            0
        );
        assert_eq!(p.matches_url("https://meet.jit.si/org/room"), 0);
        assert_eq!(p.matches_url("https://call.element.io/meet/room"), 0);
        assert_eq!(
            p.matches_url("https://example.org/_matrix/client/meet/room"),
            0
        );
        assert!(p.matches_url("http://[::1]:8443/alice/MOCK1") > 0);
        assert!(p.matches_url("HTTPS://MEET.EXAMPLE.COM/alice/ABCD1234") >= 80);
    }
}
