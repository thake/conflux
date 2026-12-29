//! Pure BBB 3.0 SFU camera quality debounce & remote-viewer reconciliation state machines.
//!
//! Separated from async SFU WebSocket / WebRTC I/O so threshold debouncing, presenter exemption,
//! allocation-free self-camera filtering, and off-screen viewer pagination are deterministically
//! unit-testable.

use conflux_bbb::BbbCameraQualityPolicy;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// Allocation-free check for whether a BBB 3.0 camera stream belongs to the local participant.
///
/// Matches exact `user_id`, exact `stream_id`, or official BBB 3.0 stream IDs formatted as
/// `<self_uid>_<clientSessionUUID>_<hash>`.
pub(super) fn is_self_camera_stream(stream_id: &str, user_id: &str, self_uid: &str) -> bool {
    user_id == self_uid
        || stream_id == self_uid
        || stream_id
            .strip_prefix(self_uid)
            .is_some_and(|rest| rest.starts_with('_'))
}

/// Trailing-edge debouncer for BBB 3.0 `cameraQualityThresholds` bitrate & height caps.
///
/// Unlike naive gate-and-drop checks, updates that arrive inside the debounce window are retained
/// as `pending_target` and applied automatically when [`Self::poll_due`] fires at
/// [`Self::next_deadline`], ensuring burst joins never leave outbound quality stuck at an
/// intermediate threshold.
#[derive(Debug, Default)]
pub(super) struct CameraThresholdDebouncer {
    applied: (u32, u32),
    last_applied_at: Option<Instant>,
    pending_target: Option<(u32, u32)>,
    next_apply_at: Option<Instant>,
}

impl CameraThresholdDebouncer {
    pub(super) fn new(initial_cap_bps: u32, initial_max_height: u32) -> Self {
        Self {
            applied: (initial_cap_bps, initial_max_height),
            last_applied_at: None,
            pending_target: None,
            next_apply_at: None,
        }
    }

    /// Evaluates `policy` for `(active_cameras, is_privileged)` at `now`.
    /// Returns `Some((cap_bps, max_height))` immediately if due, or schedules a trailing apply
    /// retrievable via [`Self::next_deadline`] and [`Self::poll_due`].
    pub(super) fn evaluate(
        &mut self,
        policy: &BbbCameraQualityPolicy,
        active_cameras: usize,
        is_privileged: bool,
        now: Instant,
    ) -> Option<(u32, u32)> {
        let target = (
            policy
                .resolve_bitrate_cap_bps(active_cameras, is_privileged)
                .unwrap_or(0),
            policy
                .resolve_max_height(active_cameras, is_privileged)
                .unwrap_or(0),
        );
        if target == self.applied {
            self.pending_target = None;
            self.next_apply_at = None;
            return None;
        }
        let debounce = Duration::from_millis(policy.debounce_ms);
        let due_at = self.last_applied_at.map(|t| t + debounce);
        if due_at.is_none_or(|d| now >= d) {
            self.applied = target;
            self.last_applied_at = Some(now);
            self.pending_target = None;
            self.next_apply_at = None;
            Some(target)
        } else {
            self.pending_target = Some(target);
            self.next_apply_at = due_at;
            None
        }
    }

    /// Returns the deadline at which a queued trailing update becomes due, if any.
    pub(super) fn next_deadline(&self) -> Option<Instant> {
        self.next_apply_at
    }

    /// Flushes a queued trailing update if `now >= next_deadline()`.
    pub(super) fn poll_due(&mut self, now: Instant) -> Option<(u32, u32)> {
        let deadline = self.next_apply_at?;
        if now < deadline {
            return None;
        }
        self.next_apply_at = None;
        let target = self.pending_target.take()?;
        if target == self.applied {
            return None;
        }
        self.applied = target;
        self.last_applied_at = Some(now);
        Some(target)
    }
}

/// Output plan computed by [`CameraViewerReconciler::reconcile`].
#[derive(Debug, Default)]
pub(super) struct CameraReconcilePlan {
    /// Remote cameras to announce (or re-announce with an updated non-empty display name).
    pub(super) announcements: Vec<(String, String)>,
    /// Departed remote cameras that were already paused off-screen and still need `video_ended`.
    pub(super) ended_offscreen: Vec<String>,
    /// Remote cameras that should be actively subscribed right now (`(stream_id, user_name)`).
    pub(super) wanted_streams: Vec<(String, String)>,
    /// Set of `stream_id`s that should remain subscribed.
    pub(super) wanted_ids: HashSet<String>,
    /// Set of all currently active `stream_id`s reported by BBB GraphQL.
    pub(super) all_active_ids: HashSet<String>,
}

/// Pure reconciliation state for remote BBB 3.0 SFU camera subscriptions & Gallery paging.
#[derive(Debug, Default)]
pub(super) struct CameraViewerReconciler {
    prev_active_ids: HashSet<String>,
    announced_labels: HashMap<String, String>,
    hidden_mids: HashSet<String>,
}

impl CameraViewerReconciler {
    /// Updates off-screen visibility for `mid`; returns `true` if visibility changed.
    pub(super) fn set_mid_visible(&mut self, mid: String, visible: bool) -> bool {
        if visible {
            self.hidden_mids.remove(&mid)
        } else {
            self.hidden_mids.insert(mid)
        }
    }

    /// Computes announcements, off-screen departures, and wanted subscriptions for `latest_streams`.
    pub(super) fn reconcile(
        &mut self,
        latest_streams: &[(String, String, String)],
        self_uid: &str,
        policy: &BbbCameraQualityPolicy,
        currently_subscribed_ids: &HashSet<String>,
    ) -> CameraReconcilePlan {
        let mut plan = CameraReconcilePlan {
            all_active_ids: latest_streams.iter().map(|(s, _, _)| s.clone()).collect(),
            ..Default::default()
        };

        for gone in self.prev_active_ids.difference(&plan.all_active_ids) {
            self.announced_labels.remove(gone);
            if !is_self_camera_stream(gone, "", self_uid)
                && !currently_subscribed_ids.contains(gone)
            {
                plan.ended_offscreen.push(gone.clone());
            }
        }
        self.hidden_mids.retain(|m| plan.all_active_ids.contains(m));
        self.prev_active_ids = plan.all_active_ids.clone();

        let max_subs = if policy.pagination_enabled {
            policy.max_visible_webcams.max(1)
        } else {
            usize::MAX
        };

        for (stream_id, user_id, user_name) in latest_streams {
            if is_self_camera_stream(stream_id, user_id, self_uid) {
                continue;
            }
            let should_announce = match self.announced_labels.get(stream_id) {
                None => true,
                Some(prev) => prev.trim().is_empty() && !user_name.trim().is_empty(),
            };
            if should_announce {
                self.announced_labels
                    .insert(stream_id.clone(), user_name.clone());
                plan.announcements
                    .push((stream_id.clone(), user_name.clone()));
            }
            if !self.hidden_mids.contains(stream_id) && plan.wanted_streams.len() < max_subs {
                plan.wanted_ids.insert(stream_id.clone());
                plan.wanted_streams
                    .push((stream_id.clone(), user_name.clone()));
            }
        }
        plan
    }
}

/// Pure generation-gated state machine for remote BBB 3.0 SFU screenshare viewer lifecycle.
///
/// Guarantees:
/// 1. Duplicate/seeded `ScreenShareStarted` events while a negotiation is already active or
///    in-flight NEVER bump `generation` (eliminating self-cancellation).
/// 2. `ScreenShareStopped` clears `want_active` and bumps `generation` so any in-flight task
///    is invalidated; an immediate subsequent `ScreenShareStarted` (presenter takeover) spawns
///    a fresh negotiation with a strictly higher generation.
#[derive(Debug, Default)]
pub(super) struct RemoteScreenCoordinator {
    want_active: bool,
    generation: u64,
}

impl RemoteScreenCoordinator {
    pub(super) fn on_started(
        &mut self,
        local_sharing: bool,
        has_active_handle: bool,
        has_inflight_task: bool,
    ) -> Option<u64> {
        self.want_active = true;
        if local_sharing || has_active_handle || has_inflight_task {
            return None;
        }
        self.generation = self.generation.wrapping_add(1);
        Some(self.generation)
    }

    pub(super) fn on_stopped(&mut self) -> u64 {
        self.want_active = false;
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    pub(super) fn on_local_takeover(&mut self) -> u64 {
        self.want_active = false;
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    #[cfg(test)]
    pub(super) fn should_commit(&self, task_gen: u64, closed: bool, local_sharing: bool) -> bool {
        !closed && !local_sharing && self.want_active && self.generation == task_gen
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_camera_stream_matches_exact_and_prefixed_only() {
        assert!(is_self_camera_stream("cam-1", "w_abc", "w_abc"));
        assert!(is_self_camera_stream("w_abc", "other", "w_abc"));
        assert!(is_self_camera_stream("w_abc_sess_hash", "other", "w_abc"));
        assert!(!is_self_camera_stream("w_abcdef_sess", "other", "w_abc"));
        assert!(!is_self_camera_stream("w_other_sess", "w_other", "w_abc"));
    }

    #[test]
    fn debouncer_applies_trailing_update_after_debounce_window() {
        let policy = BbbCameraQualityPolicy {
            debounce_ms: 2_000,
            ..Default::default()
        };
        let t0 = Instant::now();
        let mut db = CameraThresholdDebouncer::new(0, 0);

        // First threshold hit at 8 cameras applies immediately.
        let first = db.evaluate(&policy, 8, false, t0);
        assert_eq!(first, Some((150_000, 240)));
        assert!(db.next_deadline().is_none());

        // Burst jump to 14 cameras 500ms later is queued, NOT dropped!
        let t1 = t0 + Duration::from_millis(500);
        assert_eq!(db.evaluate(&policy, 14, false, t1), None);
        assert_eq!(db.next_deadline(), Some(t0 + Duration::from_millis(2_000)));

        // Still before deadline -> not yet due.
        assert_eq!(db.poll_due(t0 + Duration::from_millis(1_999)), None);
        // Once deadline elapses -> trailing 14-camera cap applies!
        assert_eq!(
            db.poll_due(t0 + Duration::from_millis(2_000)),
            Some((100_000, 120))
        );
        assert!(db.next_deadline().is_none());

        // Presenter privilege overrides to uncapped (0, 0) after debounce.
        let t3 = t0 + Duration::from_millis(4_500);
        assert_eq!(db.evaluate(&policy, 14, true, t3), Some((0, 0)));
    }

    #[test]
    fn reconciler_announces_all_paginates_visible_and_reannounces_resolved_name() {
        let policy = BbbCameraQualityPolicy {
            pagination_enabled: true,
            max_visible_webcams: 2,
            ..Default::default()
        };
        let mut rec = CameraViewerReconciler::default();
        let streams = vec![
            ("w_self_1".into(), "w_self".into(), "Me".into()),
            ("cam-1".into(), "u1".into(), "".into()),
            ("cam-2".into(), "u2".into(), "Bob".into()),
            ("cam-3".into(), "u3".into(), "Cara".into()),
        ];

        let plan1 = rec.reconcile(&streams, "w_self", &policy, &HashSet::new());
        assert_eq!(plan1.announcements.len(), 3);
        assert_eq!(plan1.wanted_streams.len(), 2);
        assert!(plan1.wanted_ids.contains("cam-1"));
        assert!(plan1.wanted_ids.contains("cam-2"));
        assert!(!plan1.wanted_ids.contains("cam-3"));

        // Hide cam-1 and update its empty name to "Alice"; cam-3 becomes wanted!
        assert!(rec.set_mid_visible("cam-1".into(), false));
        let streams2 = vec![
            ("cam-1".into(), "u1".into(), "Alice".into()),
            ("cam-2".into(), "u2".into(), "Bob".into()),
            ("cam-3".into(), "u3".into(), "Cara".into()),
        ];
        let sub_now: HashSet<String> = ["cam-1".into(), "cam-2".into()].into_iter().collect();
        let plan2 = rec.reconcile(&streams2, "w_self", &policy, &sub_now);
        assert_eq!(plan2.announcements, vec![("cam-1".into(), "Alice".into())]);
        assert!(plan2.wanted_ids.contains("cam-2"));
        assert!(plan2.wanted_ids.contains("cam-3"));
        assert!(!plan2.wanted_ids.contains("cam-1"));

        // If cam-1 stops while paused off-screen (no longer in sub_now), emit ended_offscreen.
        let streams3 = vec![
            ("cam-2".into(), "u2".into(), "Bob".into()),
            ("cam-3".into(), "u3".into(), "Cara".into()),
        ];
        let sub_now2: HashSet<String> = ["cam-2".into(), "cam-3".into()].into_iter().collect();
        let plan3 = rec.reconcile(&streams3, "w_self", &policy, &sub_now2);
        assert_eq!(plan3.ended_offscreen, vec!["cam-1".to_string()]);
    }

    #[test]
    fn remote_screen_coordinator_ignores_duplicate_start_and_recovers_on_takeover() {
        let mut coord = RemoteScreenCoordinator::default();
        // Initial start spawns generation 1.
        let g1 = coord.on_started(false, false, false);
        assert_eq!(g1, Some(1));
        assert!(coord.should_commit(1, false, false));

        // Duplicate/seeded ScreenShareStarted while task 1 is in-flight MUST NOT bump gen
        // or self-cancel task 1.
        assert_eq!(coord.on_started(false, false, true), None);
        assert!(coord.should_commit(1, false, false));

        // Rapid presenter takeover: Stop invalidates task 1 (gen -> 2), then Start (after
        // aborting task 1) immediately spawns generation 3.
        assert_eq!(coord.on_stopped(), 2);
        assert!(!coord.should_commit(1, false, false));
        let g3 = coord.on_started(false, false, false);
        assert_eq!(g3, Some(3));
        assert!(!coord.should_commit(1, false, false));
        assert!(coord.should_commit(3, false, false));
        assert!(!coord.should_commit(3, true, false));
        assert!(!coord.should_commit(3, false, true));

        // Local presenter takeover invalidates generation 3 so no stale remote viewer commits,
        // and once local sharing stops, a subsequent remote presenter gets generation 5.
        assert_eq!(coord.on_local_takeover(), 4);
        assert!(!coord.should_commit(3, false, false));
        assert_eq!(coord.on_started(false, false, false), Some(5));
        assert!(coord.should_commit(5, false, false));
    }
}
