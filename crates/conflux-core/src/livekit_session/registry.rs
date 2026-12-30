//! Pure single-lock track, participant, mid, and viewport state registry for [`super::LiveKitSession`].
//!
//! Consolidates the 11 independent routing maps into one coherent data structure so updates
//! across `ParticipantUpdated`, `ParticipantLeft`, `OfferReceived`, and `Reconnected` are atomic
//! and unit-testable without async I/O.

use super::sdp_helpers::effective_participant_label;
use super::{LiveKitSubscribeMode, ViewportSpec};
use conflux_livekit::{LiveKitJoinInfo, LiveKitParticipant, LiveKitTrackKind, LiveKitTrackSource};
use std::collections::{HashMap, HashSet};

/// Snapshot of internal map sizes for memory-leak / churn regression testing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveKitSessionStateCounts {
    pub track_labels: usize,
    pub participant_labels: usize,
    pub mid_labels: usize,
    pub track_to_mid: usize,
    pub mid_to_track_sid: usize,
    pub desired_viewports: usize,
    pub participant_video_tracks: usize,
    pub participant_audio_tracks: usize,
    pub pending_pub_candidates: usize,
    pub pending_sub_candidates: usize,
}

#[derive(Debug, Default)]
pub(super) struct ParticipantUpdateOutcome {
    pub(super) video_ended: Vec<String>,
    pub(super) audio_ended: Vec<String>,
    pub(super) tracks_to_subscribe: Vec<String>,
}

#[derive(Debug, Default)]
pub(super) struct OfferMidsOutcome {
    pub(super) newly_added_video: Vec<(String, String)>,
    pub(super) video_ended: Vec<String>,
    pub(super) audio_ended: Vec<String>,
}

#[derive(Debug, Default)]
pub(super) struct LiveKitTrackRegistry {
    track_labels: HashMap<String, String>,
    participant_labels: HashMap<String, String>,
    mid_labels: HashMap<String, String>,
    track_to_mid: HashMap<String, String>,
    mid_to_track_sid: HashMap<String, String>,
    desired_viewports: HashMap<String, ViewportSpec>,
    participant_video_tracks: HashMap<String, HashSet<String>>,
    participant_audio_tracks: HashMap<String, HashSet<String>>,
    muted_video_mids: HashSet<String>,
    active_video_mids: HashSet<String>,
    active_audio_mids: HashSet<String>,
    subscribed_remote_tracks: HashSet<String>,
}

impl LiveKitTrackRegistry {
    /// Hydrates initial participant & track labels from `JoinResponse` and returns any selective
    /// subscription requests (`(participant_sid, track_sids)`) required when
    /// `mode == LiveKitSubscribeMode::Selective`.
    pub(super) fn hydrate_from_join(
        &mut self,
        join_info: &LiveKitJoinInfo,
        mode: LiveKitSubscribeMode,
    ) -> Vec<(String, Vec<String>)> {
        let mut initial_sub_requests = Vec::new();
        for p in &join_info.other_participants {
            let display_lbl = effective_participant_label(&p.name, &p.identity, &p.sid);
            self.participant_labels
                .insert(p.sid.clone(), display_lbl.clone());
            let v_entry = self
                .participant_video_tracks
                .entry(p.sid.clone())
                .or_default();
            let a_entry = self
                .participant_audio_tracks
                .entry(p.sid.clone())
                .or_default();
            let mut to_sub = Vec::new();
            for t in &p.tracks {
                if !matches!(t.kind, LiveKitTrackKind::Video | LiveKitTrackKind::Audio) {
                    continue;
                }
                let lbl = if t.source == LiveKitTrackSource::ScreenShare {
                    format!("{display_lbl} (Screen Share)")
                } else {
                    display_lbl.clone()
                };
                self.track_labels.insert(t.sid.clone(), lbl);
                match t.kind {
                    LiveKitTrackKind::Video => {
                        v_entry.insert(t.sid.clone());
                    }
                    LiveKitTrackKind::Audio => {
                        a_entry.insert(t.sid.clone());
                    }
                    _ => {}
                }
                if mode.needs_explicit_subscribe()
                    && !t.sid.is_empty()
                    && self.subscribed_remote_tracks.insert(t.sid.clone())
                {
                    to_sub.push(t.sid.clone());
                }
            }
            if !to_sub.is_empty() {
                initial_sub_requests.push((p.sid.clone(), to_sub));
            }
        }
        initial_sub_requests
    }

    pub(super) fn apply_participant_updated(
        &mut self,
        p: &LiveKitParticipant,
        local_sid: &str,
        local_identity: &str,
        mode: LiveKitSubscribeMode,
    ) -> ParticipantUpdateOutcome {
        let mut out = ParticipantUpdateOutcome::default();
        // Match BOTH `local_sid` AND `local_identity` so a `full_rejoin` that assigns a new
        // server-side `local_sid` never causes Selective mode to self-subscribe to our own tracks.
        let is_remote = (local_sid.is_empty() || p.sid != local_sid)
            && (local_identity.is_empty() || p.identity != local_identity);
        let mut current_video_sids = HashSet::new();
        let mut current_audio_sids = HashSet::new();
        let display_lbl = effective_participant_label(&p.name, &p.identity, &p.sid);
        self.participant_labels
            .insert(p.sid.clone(), display_lbl.clone());
        for t in &p.tracks {
            if !matches!(t.kind, LiveKitTrackKind::Video | LiveKitTrackKind::Audio) {
                continue;
            }
            let lbl = if t.source == LiveKitTrackSource::ScreenShare {
                format!("{display_lbl} (Screen Share)")
            } else {
                display_lbl.clone()
            };
            self.track_labels.insert(t.sid.clone(), lbl.clone());
            if let Some(mid) = self.track_to_mid.get(&t.sid) {
                self.mid_labels.insert(mid.clone(), lbl);
            }
            if mode.needs_explicit_subscribe()
                && is_remote
                && !t.sid.is_empty()
                && self.subscribed_remote_tracks.insert(t.sid.clone())
            {
                out.tracks_to_subscribe.push(t.sid.clone());
            }
            match t.kind {
                LiveKitTrackKind::Video => {
                    current_video_sids.insert(t.sid.clone());
                    if let Some(mid) = self.track_to_mid.get(&t.sid) {
                        if t.muted {
                            if self.muted_video_mids.insert(mid.clone()) {
                                out.video_ended.push(mid.clone());
                            }
                        } else {
                            self.muted_video_mids.remove(mid);
                        }
                    }
                }
                LiveKitTrackKind::Audio => {
                    current_audio_sids.insert(t.sid.clone());
                }
                _ => {}
            }
        }
        if let Some(prev_sids) = self
            .participant_video_tracks
            .insert(p.sid.clone(), current_video_sids.clone())
        {
            for removed_sid in prev_sids.difference(&current_video_sids) {
                self.remove_video_track_sid(removed_sid, &mut out.video_ended);
            }
        }
        if let Some(prev_audio_sids) = self
            .participant_audio_tracks
            .insert(p.sid.clone(), current_audio_sids.clone())
        {
            for removed_sid in prev_audio_sids.difference(&current_audio_sids) {
                self.remove_audio_track_sid(removed_sid, &mut out.audio_ended);
            }
        }
        out
    }

    pub(super) fn apply_participant_left(&mut self, sid: &str) -> (Vec<String>, Vec<String>) {
        let mut video_ended = Vec::new();
        let mut audio_ended = Vec::new();
        self.participant_labels.remove(sid);
        if let Some(sids) = self.participant_video_tracks.remove(sid) {
            for track_sid in sids {
                self.remove_video_track_sid(&track_sid, &mut video_ended);
            }
        }
        if let Some(audio_sids) = self.participant_audio_tracks.remove(sid) {
            for track_sid in audio_sids {
                self.remove_audio_track_sid(&track_sid, &mut audio_ended);
            }
        }
        (video_ended, audio_ended)
    }

    pub(super) fn apply_offer_mids(
        &mut self,
        parsed_video: Vec<(String, String)>,
        inactive_video: Vec<String>,
        parsed_audio: Vec<(String, String)>,
        inactive_audio: Vec<String>,
    ) -> OfferMidsOutcome {
        let mut out = OfferMidsOutcome::default();
        for (mid, track_id) in parsed_video {
            let prev_tid = self.mid_to_track_sid.get(&mid).cloned();
            let rebound = prev_tid
                .as_deref()
                .is_some_and(|prev| prev != track_id.as_str());
            if let Some(prev) = prev_tid
                && rebound
            {
                if self.track_to_mid.get(&prev).map(String::as_str) == Some(mid.as_str()) {
                    self.track_to_mid.remove(&prev);
                }
                if self.active_video_mids.contains(&mid) {
                    self.mid_labels.remove(&mid);
                    self.desired_viewports.remove(&mid);
                    self.muted_video_mids.remove(&mid);
                    out.video_ended.push(mid.clone());
                }
            }
            let is_new = self.active_video_mids.insert(mid.clone());
            self.track_to_mid.insert(track_id.clone(), mid.clone());
            self.mid_to_track_sid.insert(mid.clone(), track_id.clone());
            if is_new || rebound {
                out.newly_added_video.push((mid.clone(), track_id.clone()));
            }
            if let Some(lbl) = self.track_labels.get(&track_id) {
                self.mid_labels.insert(mid, lbl.clone());
            }
        }
        for (mid, track_id) in parsed_audio {
            let prev_tid = self.mid_to_track_sid.get(&mid).cloned();
            let rebound = prev_tid
                .as_deref()
                .is_some_and(|prev| prev != track_id.as_str());
            if let Some(prev) = prev_tid
                && rebound
            {
                if self.track_to_mid.get(&prev).map(String::as_str) == Some(mid.as_str()) {
                    self.track_to_mid.remove(&prev);
                }
                if self.active_audio_mids.contains(&mid) {
                    self.mid_labels.remove(&mid);
                    out.audio_ended.push(mid.clone());
                }
            }
            self.active_audio_mids.insert(mid.clone());
            self.track_to_mid.insert(track_id.clone(), mid.clone());
            self.mid_to_track_sid.insert(mid.clone(), track_id.clone());
            if let Some(lbl) = self.track_labels.get(&track_id) {
                self.mid_labels.insert(mid, lbl.clone());
            }
        }
        for ended_mid in inactive_video {
            if self.active_video_mids.remove(&ended_mid) {
                self.mid_labels.remove(&ended_mid);
                self.mid_to_track_sid.remove(&ended_mid);
                self.desired_viewports.remove(&ended_mid);
                self.muted_video_mids.remove(&ended_mid);
                self.track_to_mid.retain(|_, m| m != &ended_mid);
                out.video_ended.push(ended_mid);
            }
        }
        for ended_mid in inactive_audio {
            if self.active_audio_mids.remove(&ended_mid) {
                self.mid_labels.remove(&ended_mid);
                self.mid_to_track_sid.remove(&ended_mid);
                self.track_to_mid.retain(|_, m| m != &ended_mid);
                out.audio_ended.push(ended_mid);
            }
        }
        out
    }

    pub(super) fn prune_stale_after_sub_recreate(
        &mut self,
        parsed_v_mids: &HashSet<String>,
        parsed_a_mids: &HashSet<String>,
    ) -> (Vec<String>, Vec<String>) {
        let stale_v: Vec<String> = self
            .active_video_mids
            .iter()
            .filter(|m| !parsed_v_mids.contains(*m))
            .cloned()
            .collect();
        for mid in &stale_v {
            self.active_video_mids.remove(mid);
            self.mid_labels.remove(mid);
            self.mid_to_track_sid.remove(mid);
            self.desired_viewports.remove(mid);
            self.muted_video_mids.remove(mid);
            self.track_to_mid.retain(|_, m| m != mid);
        }
        let stale_a: Vec<String> = self
            .active_audio_mids
            .iter()
            .filter(|m| !parsed_a_mids.contains(*m))
            .cloned()
            .collect();
        for mid in &stale_a {
            self.active_audio_mids.remove(mid);
            self.mid_labels.remove(mid);
            self.mid_to_track_sid.remove(mid);
            self.track_to_mid.retain(|_, m| m != mid);
        }
        (stale_v, stale_a)
    }

    pub(super) fn clear_on_full_rejoin(&mut self) -> (Vec<String>, Vec<String>) {
        let stale_v: Vec<String> = self.active_video_mids.drain().collect();
        let stale_a: Vec<String> = self.active_audio_mids.drain().collect();
        self.track_labels.clear();
        self.mid_labels.clear();
        self.participant_labels.clear();
        self.participant_video_tracks.clear();
        self.participant_audio_tracks.clear();
        self.track_to_mid.clear();
        self.mid_to_track_sid.clear();
        self.desired_viewports.clear();
        self.muted_video_mids.clear();
        self.subscribed_remote_tracks.clear();
        (stale_v, stale_a)
    }

    /// Updates `desired_viewports` for an active video `mid`. Returns `Some((track_sid, prev_viewport))`
    /// when the viewport changed so callers can roll back to `prev_viewport` via
    /// [`Self::restore_desired_viewport`] if the network RPC fails. Rejects departed/unknown mids
    /// so late UI viewport reports racing behind `video_ended` never leak `desired_viewports`.
    pub(super) fn set_desired_viewport(
        &mut self,
        mid: &str,
        key: ViewportSpec,
    ) -> Option<(String, Option<ViewportSpec>)> {
        if !self.active_video_mids.contains(mid) {
            self.desired_viewports.remove(mid);
            return None;
        }
        let track_sid = self.mid_to_track_sid.get(mid)?.clone();
        let prev = self.desired_viewports.get(mid).copied();
        if prev == Some(key) {
            return None;
        }
        self.desired_viewports.insert(mid.to_string(), key);
        Some((track_sid, prev))
    }

    /// Restores `desired_viewports` for `mid` after a failed `UpdateTrackSettings` RPC so future
    /// retries with the same viewport are not suppressed.
    pub(super) fn restore_desired_viewport(
        &mut self,
        mid: &str,
        attempted: ViewportSpec,
        prev: Option<ViewportSpec>,
    ) {
        if self.desired_viewports.get(mid).copied() == Some(attempted) {
            match prev {
                Some(p) => {
                    self.desired_viewports.insert(mid.to_string(), p);
                }
                None => {
                    self.desired_viewports.remove(mid);
                }
            }
        }
    }

    /// Rolls back `subscribed_remote_tracks` entries after a failed selective `UpdateSubscription`
    /// RPC so subsequent `ParticipantUpdated` events can retry subscribing cleanly.
    pub(super) fn rollback_subscribed_tracks(&mut self, track_sids: &[String]) {
        for sid in track_sids {
            self.subscribed_remote_tracks.remove(sid);
        }
    }

    pub(super) fn desired_viewport(&self, mid: &str) -> Option<ViewportSpec> {
        self.desired_viewports.get(mid).copied()
    }

    pub(super) fn mid_label(&self, mid: &str) -> Option<String> {
        self.mid_labels.get(mid).cloned()
    }

    pub(super) fn participant_label(&self, sid: &str) -> Option<String> {
        self.participant_labels.get(sid).cloned()
    }

    pub(super) fn counts(
        &self,
        pending_pub: usize,
        pending_sub: usize,
    ) -> LiveKitSessionStateCounts {
        LiveKitSessionStateCounts {
            track_labels: self.track_labels.len(),
            participant_labels: self.participant_labels.len(),
            mid_labels: self.mid_labels.len(),
            track_to_mid: self.track_to_mid.len(),
            mid_to_track_sid: self.mid_to_track_sid.len(),
            desired_viewports: self.desired_viewports.len(),
            participant_video_tracks: self.participant_video_tracks.len(),
            participant_audio_tracks: self.participant_audio_tracks.len(),
            pending_pub_candidates: pending_pub,
            pending_sub_candidates: pending_sub,
        }
    }

    fn remove_video_track_sid(&mut self, sid: &str, video_ended: &mut Vec<String>) {
        self.subscribed_remote_tracks.remove(sid);
        self.track_labels.remove(sid);
        if let Some(mid) = self.track_to_mid.remove(sid)
            && self.mid_to_track_sid.get(&mid).map(String::as_str) == Some(sid)
        {
            self.active_video_mids.remove(&mid);
            self.mid_to_track_sid.remove(&mid);
            self.desired_viewports.remove(&mid);
            self.mid_labels.remove(&mid);
            self.muted_video_mids.remove(&mid);
            video_ended.push(mid);
        }
    }

    fn remove_audio_track_sid(&mut self, sid: &str, audio_ended: &mut Vec<String>) {
        self.subscribed_remote_tracks.remove(sid);
        self.track_labels.remove(sid);
        if let Some(mid) = self.track_to_mid.remove(sid)
            && self.mid_to_track_sid.get(&mid).map(String::as_str) == Some(sid)
        {
            self.active_audio_mids.remove(&mid);
            self.mid_to_track_sid.remove(&mid);
            self.mid_labels.remove(&mid);
            audio_ended.push(mid);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use conflux_livekit::LiveKitTrackInfo;

    #[test]
    fn clear_on_full_rejoin_zeroes_all_registry_maps_and_viewport_rollback_allows_retry() {
        let mut reg = LiveKitTrackRegistry::default();
        let p = LiveKitParticipant {
            sid: "PA_1".into(),
            identity: "alice".into(),
            name: "Alice".into(),
            state: conflux_livekit::LiveKitParticipantState::Active,
            can_publish: None,
            can_publish_data: None,
            tracks: vec![
                LiveKitTrackInfo {
                    sid: "TR_V1".into(),
                    name: "camera".into(),
                    kind: LiveKitTrackKind::Video,
                    source: LiveKitTrackSource::Camera,
                    muted: false,
                    width: 640,
                    height: 360,
                },
                LiveKitTrackInfo {
                    sid: "TR_A1".into(),
                    name: "mic".into(),
                    kind: LiveKitTrackKind::Audio,
                    source: LiveKitTrackSource::Microphone,
                    muted: false,
                    width: 0,
                    height: 0,
                },
            ],
        };
        let out1 =
            reg.apply_participant_updated(&p, "LOCAL", "self-id", LiveKitSubscribeMode::Selective);
        assert_eq!(out1.tracks_to_subscribe.len(), 2);
        // Second identical update without rollback should not re-request already-subscribed tracks.
        let out2 =
            reg.apply_participant_updated(&p, "LOCAL", "self-id", LiveKitSubscribeMode::Selective);
        assert!(out2.tracks_to_subscribe.is_empty());
        // Rolling back failed subscription RPC re-enables retry on subsequent ParticipantUpdated.
        reg.rollback_subscribed_tracks(&out1.tracks_to_subscribe);
        let out3 =
            reg.apply_participant_updated(&p, "LOCAL", "self-id", LiveKitSubscribeMode::Selective);
        assert_eq!(out3.tracks_to_subscribe.len(), 2);
        // Local participant after `full_rejoin` gets a new SID while keeping `local_identity`;
        // Selective mode must NOT self-subscribe to our own tracks.
        let self_rejoined = LiveKitParticipant {
            sid: "PA_NEW_LOCAL_SID".into(),
            identity: "self-id".into(),
            name: "Me".into(),
            state: conflux_livekit::LiveKitParticipantState::Active,
            can_publish: None,
            can_publish_data: None,
            tracks: p.tracks.clone(),
        };
        let out_self = reg.apply_participant_updated(
            &self_rejoined,
            "LOCAL",
            "self-id",
            LiveKitSubscribeMode::Selective,
        );
        assert!(out_self.tracks_to_subscribe.is_empty());
        let _ = reg.apply_offer_mids(
            vec![("0".into(), "TR_V1".into())],
            vec![],
            vec![("1".into(), "TR_A1".into())],
            vec![],
        );

        // Simulate failed UpdateTrackSettings RPC -> rollback lets identical retry run again.
        let vp = (640, 360, true, 1);
        let (sid, prev) = reg.set_desired_viewport("0", vp).expect("first send");
        assert_eq!(sid, "TR_V1");
        assert_eq!(prev, None);
        assert!(reg.set_desired_viewport("0", vp).is_none());
        reg.restore_desired_viewport("0", vp, prev);
        assert!(
            reg.set_desired_viewport("0", vp).is_some(),
            "rollback must re-enable retry for same viewport"
        );

        // Full rejoin must zero ALL 10 tracked map/queue counters without leaks.
        let (stale_v, stale_a) = reg.clear_on_full_rejoin();
        assert_eq!(stale_v, vec!["0".to_string()]);
        assert_eq!(stale_a, vec!["1".to_string()]);
        let counts = reg.counts(0, 0);
        assert_eq!(
            counts,
            LiveKitSessionStateCounts {
                track_labels: 0,
                participant_labels: 0,
                mid_labels: 0,
                track_to_mid: 0,
                mid_to_track_sid: 0,
                desired_viewports: 0,
                participant_video_tracks: 0,
                participant_audio_tracks: 0,
                pending_pub_candidates: 0,
                pending_sub_candidates: 0,
            }
        );
    }

    #[test]
    fn recycled_mid_unaliases_old_track_and_emits_newly_added_video() {
        let mut reg = LiveKitTrackRegistry::default();
        let alice = LiveKitParticipant {
            sid: "PA_ALICE".into(),
            identity: "alice".into(),
            name: "Alice".into(),
            state: conflux_livekit::LiveKitParticipantState::Active,
            can_publish: None,
            can_publish_data: None,
            tracks: vec![LiveKitTrackInfo {
                sid: "TR_OLD".into(),
                name: "camera".into(),
                kind: LiveKitTrackKind::Video,
                source: LiveKitTrackSource::Camera,
                muted: false,
                width: 640,
                height: 360,
            }],
        };
        let bob = LiveKitParticipant {
            sid: "PA_BOB".into(),
            identity: "bob".into(),
            name: "Bob".into(),
            state: conflux_livekit::LiveKitParticipantState::Active,
            can_publish: None,
            can_publish_data: None,
            tracks: vec![LiveKitTrackInfo {
                sid: "TR_NEW".into(),
                name: "camera".into(),
                kind: LiveKitTrackKind::Video,
                source: LiveKitTrackSource::Camera,
                muted: false,
                width: 640,
                height: 360,
            }],
        };
        let _ = reg.apply_participant_updated(&alice, "LOCAL", "self", LiveKitSubscribeMode::Auto);
        let _ = reg.apply_participant_updated(&bob, "LOCAL", "self", LiveKitSubscribeMode::Auto);

        // Initial offer binds mid "0" to TR_OLD.
        let out1 =
            reg.apply_offer_mids(vec![("0".into(), "TR_OLD".into())], vec![], vec![], vec![]);
        assert_eq!(out1.newly_added_video, vec![("0".into(), "TR_OLD".into())]);
        assert_eq!(reg.mid_label("0").as_deref(), Some("Alice"));

        // Re-offer recycles mid "0" to TR_NEW: must emit video_ended("0"), report ("0", "TR_NEW")
        // in newly_added_video, update label to Bob, and unalias TR_OLD.
        let out2 =
            reg.apply_offer_mids(vec![("0".into(), "TR_NEW".into())], vec![], vec![], vec![]);
        assert_eq!(out2.video_ended, vec!["0".to_string()]);
        assert_eq!(out2.newly_added_video, vec![("0".into(), "TR_NEW".into())]);
        assert_eq!(reg.mid_label("0").as_deref(), Some("Bob"));

        // Subsequent ParticipantLeft for Alice (carrying TR_OLD) MUST NOT kill recycled mid "0".
        let (ended_v, _) = reg.apply_participant_left("PA_ALICE");
        assert!(ended_v.is_empty());
        assert_eq!(reg.mid_label("0").as_deref(), Some("Bob"));
        let vp_res = reg.set_desired_viewport("0", (640, 360, true, 1));
        assert_eq!(vp_res, Some(("TR_NEW".to_string(), None)));

        // Late viewport update for departed/unknown mid MUST NOT leak into desired_viewports.
        assert_eq!(
            reg.set_desired_viewport("departed-mid", (640, 360, true, 1)),
            None
        );
        assert_eq!(reg.counts(0, 0).desired_viewports, 1);

        // Non-AV tracks (Data) must not pollute track_labels or subscribed_remote_tracks.
        let data_p = LiveKitParticipant {
            sid: "PA_DATA".into(),
            identity: "bot".into(),
            name: "Bot".into(),
            state: conflux_livekit::LiveKitParticipantState::Active,
            can_publish: None,
            can_publish_data: None,
            tracks: vec![LiveKitTrackInfo {
                sid: "TR_DATA".into(),
                name: "data".into(),
                kind: LiveKitTrackKind::Data,
                source: LiveKitTrackSource::Unknown,
                muted: false,
                width: 0,
                height: 0,
            }],
        };
        let out_data = reg.apply_participant_updated(
            &data_p,
            "LOCAL",
            "self",
            LiveKitSubscribeMode::Selective,
        );
        assert!(out_data.tracks_to_subscribe.is_empty());
        let _ = reg.apply_participant_left("PA_DATA");
        let _ = reg.apply_participant_left("PA_BOB");
        assert_eq!(reg.counts(0, 0).track_labels, 0);
        assert_eq!(reg.counts(0, 0).desired_viewports, 0);
    }
}
