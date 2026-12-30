//! Roster-derived display state helpers on [`MediaState`] (screen-share activity,
//! raised hands, duplicate-safe participant mute badges, and live reaction maps).

use super::MediaState;
use std::collections::{HashMap, HashSet};

impl MediaState {
    /// Returns `true` when the inline RDP/VbSS or whiteboard surface should occupy a stage slot
    /// (suppressed when popped out, hidden whiteboard, or overridden by an active WebRTC screen share).
    pub(crate) fn is_stage_content_inline(&self) -> bool {
        let has_webrtc_ss = self
            .remote_tiles
            .iter()
            .any(|t| crate::state::is_screen_share_tile(t.ssrc, &t.label));
        self.stage_content_active
            && self.popout_window.is_none()
            && !(self.stage_is_whiteboard && (self.hide_whiteboard || has_webrtc_ss))
    }

    /// Returns the SSRC of the WebRTC screen-share tile currently hosted in the Dual-Monitor
    /// pop-out window (excluded from main-stage layout & strip spotlight counts).
    pub(crate) fn popped_webrtc_screenshare_ssrc(&self) -> Option<u32> {
        if self.popout_window.is_some() && self.screen_popped_out {
            self.remote_tiles
                .iter()
                .find(|t| crate::state::is_screen_share_tile(t.ssrc, &t.label))
                .map(|t| t.ssrc)
        } else {
            None
        }
    }

    /// Computes the number of spotlight slots reserved in Strip modes, matching `stage/layout.rs`.
    pub(crate) fn effective_strip_spotlight_slots(&self, stage_content_inline: bool) -> usize {
        if matches!(
            self.layout_mode,
            crate::state::LayoutMode::Gallery | crate::state::LayoutMode::Focus
        ) {
            return 1;
        }
        let popped_ssrc = self.popped_webrtc_screenshare_ssrc();
        let pinned_visible = self
            .pinned_ssrcs
            .iter()
            .filter(|&&s| popped_ssrc != Some(s) && self.remote_tiles.iter().any(|t| t.ssrc == s))
            .count();
        if pinned_visible > 0 {
            pinned_visible + usize::from(stage_content_inline)
        } else {
            1
        }
    }

    /// Returns `true` whenever the local user is actively sharing their screen via any
    /// transport (WebRTC, native media session, or headless test share).
    pub(crate) fn is_local_screen_sharing(&self) -> bool {
        self.screencast.is_some()
            || self.webrtc_screen_tx.is_some()
            || self.fake_screen_sharing
            || self
                .native_media
                .as_ref()
                .is_some_and(|n| n.telemetry().screen_sharing_local)
    }

    pub(crate) fn raised_hand_display_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        for id in &self.raised_hands {
            if self.self_participant_id.as_deref() == Some(id.as_str()) {
                continue;
            }
            if let Some((name, _, _)) = self.participant_meta.get(id) {
                names.push(name.clone());
            } else if let Some((_, name)) =
                self.roster_participants.iter().find(|(pid, _)| pid == id)
            {
                names.push(name.clone());
            }
        }
        names
    }

    /// Returns display names whose active (non-lobby) participants are muted.
    ///
    /// Guards against stale/duplicate participant IDs sharing the same display name (e.g. a
    /// reconnecting ghost session or lobby entry): if ANY active participant ID with that
    /// display name is unmuted, the display name is NOT reported as muted.
    pub(crate) fn muted_display_names(&self) -> Vec<String> {
        let mut unmuted_active_lower: HashSet<String> = HashSet::new();
        for (id, (name, _, in_lobby)) in &self.participant_meta {
            if self.self_participant_id.as_deref() == Some(id.as_str()) {
                continue;
            }
            if !*in_lobby && !self.muted_participants.contains(id) {
                unmuted_active_lower.insert(name.trim().to_ascii_lowercase());
            }
        }
        for (id, name) in &self.roster_participants {
            if self.self_participant_id.as_deref() == Some(id.as_str()) {
                continue;
            }
            if !self.muted_participants.contains(id) {
                unmuted_active_lower.insert(name.trim().to_ascii_lowercase());
            }
        }
        let mut names = Vec::new();
        let mut seen_lower: HashSet<String> = HashSet::new();
        for id in &self.muted_participants {
            if self.self_participant_id.as_deref() == Some(id.as_str()) {
                continue;
            }
            let resolved = self
                .participant_meta
                .get(id)
                .and_then(|(name, _, in_lobby)| (!*in_lobby).then_some(name.as_str()))
                .or_else(|| {
                    self.roster_participants
                        .iter()
                        .find(|(pid, _)| pid == id)
                        .map(|(_, name)| name.as_str())
                });
            if let Some(name) = resolved {
                let key = name.trim().to_ascii_lowercase();
                if !key.is_empty() && !unmuted_active_lower.contains(&key) && seen_lower.insert(key)
                {
                    names.push(name.to_string());
                }
            }
        }
        names
    }

    /// Records a live reaction emoji for a participant (auto-expiring after 10 seconds so
    /// transient event-only protocols like Jitsi/Element Call never leave stale badges behind).
    pub(crate) fn set_active_reaction(
        &mut self,
        participant_id: &str,
        display_name: &str,
        emoji: &str,
        from_roster: bool,
    ) {
        let trimmed = emoji.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
            self.clear_active_reaction(participant_id, display_name);
            return;
        }
        let key = if !participant_id.trim().is_empty() {
            participant_id.to_string()
        } else {
            format!("name:{}", display_name.trim().to_ascii_lowercase())
        };
        let expires_at = std::time::Instant::now() + std::time::Duration::from_secs(10);
        self.active_reactions.insert(
            key,
            (
                display_name.trim().to_string(),
                trimmed.to_string(),
                expires_at,
                from_roster,
            ),
        );
    }

    /// Returns the active reaction emoji for a participant by ID or display name.
    pub(crate) fn reaction_for_participant(
        &self,
        participant_id: &str,
        display_name: &str,
    ) -> Option<&str> {
        if !participant_id.is_empty()
            && let Some((_, em, _, _)) = self.active_reactions.get(participant_id)
        {
            return Some(em.as_str());
        }
        let name_key = format!("name:{}", display_name.trim().to_ascii_lowercase());
        if let Some((_, em, _, _)) = self.active_reactions.get(&name_key) {
            return Some(em.as_str());
        }
        // Only fall back to scanning ID-keyed reactions by display name when we have no
        // participant ID to match against (prevents cross-participant bleed on duplicate names).
        if participant_id.is_empty() {
            return self
                .active_reactions
                .values()
                .find(|(n, _, _, _)| n.eq_ignore_ascii_case(display_name.trim()))
                .map(|(_, em, _, _)| em.as_str());
        }
        None
    }

    pub(crate) fn clear_active_reaction(
        &mut self,
        participant_id: &str,
        display_name: &str,
    ) -> bool {
        let mut removed = false;
        if !participant_id.trim().is_empty() {
            removed |= self.active_reactions.remove(participant_id).is_some();
        }
        if !display_name.trim().is_empty() {
            let name_key = format!("name:{}", display_name.trim().to_ascii_lowercase());
            removed |= self.active_reactions.remove(&name_key).is_some();
        }
        removed
    }

    /// Clears a participant's reaction only if it was synced from roster state (`from_roster == true`),
    /// avoiding premature clearing on protocols where `ParticipantUpdated` carries `reaction_emoji: None`.
    pub(crate) fn clear_roster_reaction_if_present(&mut self, participant_id: &str) -> bool {
        if self
            .active_reactions
            .get(participant_id)
            .is_some_and(|(_, _, _, from_roster)| *from_roster)
        {
            self.active_reactions.remove(participant_id).is_some()
        } else {
            false
        }
    }

    /// Removes expired reaction badges and returns `true` if any badge was cleared.
    pub(crate) fn prune_expired_reactions(&mut self, now: std::time::Instant) -> bool {
        let before = self.active_reactions.len();
        self.active_reactions
            .retain(|_, (_, _, expires_at, _)| now < *expires_at);
        self.active_reactions.len() != before
    }

    /// Returns a lowercased `display_name -> emoji` map of currently active non-expired reactions.
    pub(crate) fn active_reaction_map(&self) -> HashMap<String, String> {
        let now = std::time::Instant::now();
        let mut map = HashMap::new();
        for (id, (stored_name, emoji, expires_at, _)) in &self.active_reactions {
            if now >= *expires_at || self.self_participant_id.as_deref() == Some(id.as_str()) {
                continue;
            }
            let resolved_name = self
                .participant_meta
                .get(id)
                .map(|(n, _, _)| n.as_str())
                .or_else(|| {
                    self.roster_participants
                        .iter()
                        .find(|(pid, _)| pid == id)
                        .map(|(_, n)| n.as_str())
                })
                .unwrap_or(stored_name.as_str());
            let k = resolved_name.trim().to_ascii_lowercase();
            if !k.is_empty() {
                map.insert(k, emoji.clone());
            }
        }
        map
    }

    /// Returns the active non-expired reaction emoji for the local user (self-view PiP), if any.
    pub(crate) fn self_reaction_emoji(&self, local_name: &str) -> Option<String> {
        let now = std::time::Instant::now();
        if let Some(ref sid) = self.self_participant_id {
            if let Some((_, emoji, exp, _)) = self.active_reactions.get(sid)
                && now < *exp
            {
                return Some(emoji.clone());
            }
            let target = local_name.trim();
            if !target.is_empty() {
                let name_key = format!("name:{}", target.to_ascii_lowercase());
                if let Some((_, emoji, exp, _)) = self.active_reactions.get(&name_key)
                    && now < *exp
                {
                    return Some(emoji.clone());
                }
            }
            return None;
        }
        let target = local_name.trim();
        if target.is_empty() {
            return None;
        }
        for (name, emoji, exp, _) in self.active_reactions.values() {
            if now < *exp && name.eq_ignore_ascii_case(target) {
                return Some(emoji.clone());
            }
        }
        None
    }
}
