use crate::error::{Result, SfbError};
use crate::launcher::JoinLauncherInfo;
use crate::media_negotiation::{AppSharingRole, SrtpKeyMaterial};
use crate::meeting_url::MeetingUrl;
use crate::ucwa::{AnonymousSession, OAuthChallenge, UcwaAuth, UcwaClient};
use std::sync::Arc;
use tokio::sync::RwLock;

/// Result of a read-only `probe()` against a Skype for Business server.
#[derive(Debug, Clone)]
pub struct ProbeReport {
    pub meeting_url: MeetingUrl,
    pub launcher: JoinLauncherInfo,
    pub oauth_challenge: Option<OAuthChallenge>,
}

/// Local ICE-TCP & SDES-SRTP parameters for an outbound `applicationSharing` viewer offer.
#[derive(Clone)]
pub struct AppSharingOffer {
    pub local_ip: String,
    pub public_ip: Option<String>,
    pub local_port: u16,
    pub ice_ufrag: String,
    pub ice_pwd: String,
    pub local_srtp_key: SrtpKeyMaterial,
    pub role: AppSharingRole,
}

impl std::fmt::Debug for AppSharingOffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppSharingOffer")
            .field("local_ip", &self.local_ip)
            .field("public_ip", &self.public_ip)
            .field("local_port", &self.local_port)
            .field("ice_ufrag", &self.ice_ufrag)
            .field("ice_pwd", &"[REDACTED]")
            .field("local_srtp_key", &self.local_srtp_key)
            .field("role", &self.role)
            .finish()
    }
}

/// Cloneable handle for invoking UCWA/C3P organizer moderation actions without borrowing
/// [`super::MeetingClient`].
#[derive(Clone)]
pub struct SfbModerationHandle {
    pub(super) ucwa: UcwaClient,
    pub(super) session: Arc<RwLock<Option<AnonymousSession>>>,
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
