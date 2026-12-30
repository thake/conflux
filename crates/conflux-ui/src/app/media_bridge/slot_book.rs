//! Pure remote video SSRC allocation, failure-cooldown, and decoder eviction bookkeeping.
//!
//! Separated from async GStreamer pipeline startup in [`super::webrtc_ready`] so SSRC allocation
//! (including unified `0x5353_0001` screenshare SSRC reservation across both announcement and
//! first-frame paths), cooldown windows, and non-screenshare LRU eviction are deterministically
//! unit-testable.

use std::collections::HashMap;
use std::time::{Duration, Instant};

pub(super) const SCREENSHARE_PRIMARY_SSRC: u32 = 0x5353_0001;
pub(super) const MAX_VIDEO_DECODER_TILES: usize = 16;

/// Scales maximum concurrent remote video decoder pipelines to host CPU count so 2–4 core
/// laptops without hardware decode don't oversubscribe CPU, while workstations keep 16 tiles.
pub(super) fn max_video_decoder_tiles() -> usize {
    if conflux_media::is_hw_accel_enabled() && conflux_media::probe_capabilities().any_available() {
        return MAX_VIDEO_DECODER_TILES;
    }
    let cpus = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(4);
    match cpus {
        0..=2 => 6,
        3..=4 => 9,
        _ => MAX_VIDEO_DECODER_TILES,
    }
}
pub(super) const IDLE_VIDEO_TTL: Duration = Duration::from_secs(90);
pub(super) const DECODER_EVICT_IDLE_GRACE: Duration = Duration::from_secs(2);
pub(super) const DECODER_FAILURE_COOLDOWN: Duration = Duration::from_secs(5);
const FAILURE_ENTRY_TTL: Duration = Duration::from_secs(30);

/// Pure slot registry mapping every known remote video `mid` to its UI SSRC, even when no
/// GStreamer decoder is currently running (standby / paged-off tiles).
pub(super) struct RemoteVideoSlotBook {
    announced: HashMap<String, (u32, bool)>,
    failed: HashMap<String, Instant>,
    next_ssrc: u32,
}

impl Default for RemoteVideoSlotBook {
    fn default() -> Self {
        Self {
            announced: HashMap::new(),
            failed: HashMap::new(),
            next_ssrc: 9000,
        }
    }
}

impl RemoteVideoSlotBook {
    /// Returns `Some(ssrc)` when `mid` is newly announced, or `None` if already registered.
    pub(super) fn announce(&mut self, mid: &str, is_screenshare: bool) -> Option<u32> {
        if self.announced.contains_key(mid) {
            return None;
        }
        let ssrc = self.allocate_ssrc(is_screenshare);
        self.announced
            .insert(mid.to_string(), (ssrc, is_screenshare));
        Some(ssrc)
    }

    /// Returns the existing SSRC for `mid` if previously announced, or allocates and registers a
    /// new SSRC using the exact same rules (reserving `0x5353_0001` for primary screenshare).
    pub(super) fn get_or_allocate(&mut self, mid: &str, is_screenshare: bool) -> u32 {
        if let Some(&(ssrc, _)) = self.announced.get(mid) {
            return ssrc;
        }
        let ssrc = self.allocate_ssrc(is_screenshare);
        self.announced
            .insert(mid.to_string(), (ssrc, is_screenshare));
        ssrc
    }

    fn allocate_ssrc(&mut self, is_screenshare: bool) -> u32 {
        let primary_ss_free = !self
            .announced
            .values()
            .any(|&(s, _)| s == SCREENSHARE_PRIMARY_SSRC);
        if is_screenshare && primary_ss_free {
            return SCREENSHARE_PRIMARY_SSRC;
        }
        let s = self.next_ssrc;
        self.next_ssrc = self.next_ssrc.wrapping_add(1);
        s
    }

    pub(super) fn remove_ended(&mut self, mid: &str) -> Option<u32> {
        self.failed.remove(mid);
        self.announced.remove(mid).map(|(ssrc, _)| ssrc)
    }

    pub(super) fn in_failure_cooldown(&self, mid: &str, now: Instant) -> bool {
        self.failed
            .get(mid)
            .is_some_and(|t| now.saturating_duration_since(*t) < DECODER_FAILURE_COOLDOWN)
    }

    pub(super) fn record_failure(&mut self, mid: &str, now: Instant) {
        self.failed.insert(mid.to_string(), now);
    }

    pub(super) fn clear_failure(&mut self, mid: &str) {
        self.failed.remove(mid);
    }

    pub(super) fn prune_expired_failures(&mut self, now: Instant) {
        self.failed
            .retain(|_, t| now.saturating_duration_since(*t) < FAILURE_ENTRY_TTL);
    }

    /// Formats the canonical UI tile label for `ssrc` and `is_screenshare`.
    pub(super) fn format_label(label: Option<&str>, ssrc: u32, is_screenshare: bool) -> String {
        match label {
            Some(l) if is_screenshare && !l.contains("Screen Share") => {
                format!("{l} (Screen Share)")
            }
            Some(l) if !l.trim().is_empty() => l.to_string(),
            _ if is_screenshare => "Screen Share".to_string(),
            _ => format!("Participant {}", ssrc.saturating_sub(8999)),
        }
    }

    /// Selects the stalest idle (`>= DECODER_EVICT_IDLE_GRACE`) non-screenshare decoder key to
    /// evict when at capacity, falling back to the stalest idle screenshare only if no idle
    /// camera decoder exists. Returns `None` if all slots are actively receiving frames so bursts
    /// of >16 cameras never cause GStreamer pipeline create/destroy thrashing.
    pub(super) fn choose_eviction_candidate<'a, I>(
        active_decoders: I,
        now: Instant,
    ) -> Option<String>
    where
        I: Iterator<Item = (&'a String, bool, Instant)> + Clone,
    {
        let idle = active_decoders
            .clone()
            .filter(|(_, _, t)| now.saturating_duration_since(*t) >= DECODER_EVICT_IDLE_GRACE);
        idle.clone()
            .filter(|(_, is_ss, _)| !*is_ss)
            .min_by_key(|(_, _, t)| *t)
            .or_else(|| idle.min_by_key(|(_, _, t)| *t))
            .map(|(mid, _, _)| mid.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unified_ssrc_allocation_reserves_screenshare_ssrc_regardless_of_arrival_order() {
        let mut book = RemoteVideoSlotBook::default();
        // Announcement arrives first for screenshare -> gets primary 0x5353_0001!
        assert_eq!(
            book.announce("screenshare", true),
            Some(SCREENSHARE_PRIMARY_SSRC)
        );
        // Duplicate announcement is ignored
        assert_eq!(book.announce("screenshare", true), None);
        // Subsequent first media frame reuses exact same SSRC
        assert_eq!(
            book.get_or_allocate("screenshare", true),
            SCREENSHARE_PRIMARY_SSRC
        );
        // Second simultaneous screenshare allocates from sequential pool without colliding
        assert_eq!(book.get_or_allocate("screenshare-2", true), 9000);
        // Camera gets next sequential SSRC
        assert_eq!(book.announce("cam-1", false), Some(9001));
        assert_eq!(book.remove_ended("cam-1"), Some(9001));
    }

    #[test]
    fn failure_cooldown_and_non_screenshare_lru_eviction() {
        let mut book = RemoteVideoSlotBook::default();
        let t0 = Instant::now();
        book.record_failure("mid-bad", t0);
        assert!(book.in_failure_cooldown("mid-bad", t0 + Duration::from_secs(2)));
        assert!(!book.in_failure_cooldown("mid-bad", t0 + Duration::from_secs(6)));

        let entries = [
            ("screenshare".to_string(), true, t0),
            ("cam-old".to_string(), false, t0 + Duration::from_secs(1)),
            ("cam-new".to_string(), false, t0 + Duration::from_secs(5)),
        ];
        // While all slots received frames within DECODER_EVICT_IDLE_GRACE, refuse eviction to
        // prevent GStreamer pipeline thrashing!
        let active_now = t0 + Duration::from_millis(5_500);
        let active_entries = [
            ("screenshare".to_string(), true, t0 + Duration::from_secs(5)),
            ("cam-old".to_string(), false, t0 + Duration::from_secs(4)),
            ("cam-new".to_string(), false, t0 + Duration::from_secs(5)),
        ];
        assert_eq!(
            RemoteVideoSlotBook::choose_eviction_candidate(
                active_entries.iter().map(|(m, ss, t)| (m, *ss, *t)),
                active_now,
            ),
            None
        );

        // Once a non-screenshare decoder is idle >= 2s, evict the stalest idle camera first.
        let evicted = RemoteVideoSlotBook::choose_eviction_candidate(
            entries.iter().map(|(m, ss, t)| (m, *ss, *t)),
            t0 + Duration::from_secs(6),
        );
        assert_eq!(evicted.as_deref(), Some("cam-old"));
    }
}
