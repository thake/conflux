//! Unified local audio/video/telemetry facade over WebRTC and native media sessions.
//!
//! Eliminates duplicated transport branching across UI controls, Presenter Companion,
//! Push-to-Talk, and live diagnostics polling.

use super::MediaState;

/// Transport-agnostic snapshot of local microphone status and level telemetry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct LocalMicTelemetry {
    pub(crate) speaking: bool,
    pub(crate) muted: bool,
    pub(crate) level: f64,
    pub(crate) clipping: bool,
}

impl MediaState {
    /// Returns `true` when the active call microphone (WebRTC or native media) is muted or inactive.
    pub(crate) fn is_mic_muted(&self) -> bool {
        if let Some(ref w) = self.webrtc_mic {
            w.is_muted()
        } else if let Some(ref n) = self.native_media {
            n.telemetry().mic_muted
        } else {
            true
        }
    }

    /// Returns `true` when any active call audio pipeline (WebRTC or native media) is running.
    pub(crate) fn has_active_call_audio(&self) -> bool {
        self.webrtc_mic.is_some()
            || self
                .native_media
                .as_ref()
                .is_some_and(|n| n.telemetry().audio_active)
    }

    /// Returns `true` when any local camera stream (WebRTC, native media, or raw preview) is active.
    pub(crate) fn is_camera_active(&self) -> bool {
        self.webrtc_video_tx.is_some()
            || self
                .native_media
                .as_ref()
                .is_some_and(|n| n.telemetry().camera_active)
            || self.video.is_some()
    }

    /// Transport-agnostic local mic speaking/mute/level/clipping telemetry for the active call.
    pub(crate) fn local_mic_telemetry(&self) -> LocalMicTelemetry {
        let (speaking, muted, call_lv, call_clip) = if let Some(w) = self.webrtc_mic.as_ref() {
            (
                w.is_local_speaking(),
                w.is_muted(),
                w.local_mic_level(),
                !w.is_muted() && w.dsp_stats().is_clipping_recently(3_000),
            )
        } else if let Some(n) = self.native_media.as_ref() {
            let t = n.telemetry();
            if t.audio_active {
                (
                    t.local_speaking,
                    t.mic_muted,
                    t.local_mic_level,
                    t.clipping_recently,
                )
            } else {
                (false, true, 0.0, false)
            }
        } else {
            (false, true, 0.0, false)
        };
        // Prefer active MicLevelMonitor when user explicitly clicks "Test Microphone"
        // while muted in a call so the test meter responds instead of staying flat at 0%.
        let (level, clipping) = if let Some(mon) = self.mic_monitor.as_ref() {
            if muted || call_lv <= 0.0 {
                (mon.level(), mon.is_clipping_recently(3_000))
            } else {
                (call_lv, call_clip)
            }
        } else {
            (call_lv, call_clip)
        };
        LocalMicTelemetry {
            speaking,
            muted,
            level,
            clipping,
        }
    }

    /// Formats the one-line Connection & Diagnostics popover audio status string across both
    /// WebRTC and native media transports.
    pub(crate) fn audio_stats_summary(&self) -> String {
        if let Some(w) = self.webrtc_mic.as_ref() {
            let clip_note = if !w.is_muted() && w.dsp_stats().is_clipping_recently(3_000) {
                " · ⚠ Clipping (soft-limited)"
            } else {
                ""
            };
            format!(
                "Audio: WebRTC Opus · {} pkts tx{}{clip_note}",
                w.sent_packet_count(),
                if w.is_muted() { " (muted)" } else { "" }
            )
        } else if let Some(n) = self.native_media.as_ref() {
            n.telemetry().audio_stats_summary
        } else {
            "Audio: Idle".to_string()
        }
    }

    /// Applies Push-to-Talk mute release/hold across whichever audio transport is active.
    pub(crate) fn set_active_mic_muted_for_ptt(&mut self, muted: bool) -> bool {
        if let Some(wmic) = self.webrtc_mic.as_ref() {
            wmic.set_muted(muted);
            self.webrtc_mic_wanted_muted = muted;
            self.sync_webrtc_server_mic_mute();
            return true;
        }
        if let Some(native) = self.native_media.as_ref() {
            return native.set_mic_muted(muted);
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_media_state_reports_muted_inactive_and_idle_summary() {
        let m = MediaState::new_headless();
        assert!(m.is_mic_muted());
        assert!(!m.is_camera_active());
        assert_eq!(m.audio_stats_summary(), "Audio: Idle");
        let t = m.local_mic_telemetry();
        assert!(!t.speaking);
        assert!(t.muted);
        assert_eq!(t.level, 0.0);
        assert!(!t.clipping);
    }
}
