//! Protocol-independent resilience primitives shared across all 5 Conflux protocols
//! (SfB 2019, BigBlueButton 3.0 SFU, BigBlueButton 4.0 LiveKit, Standalone LiveKit, and CMS WB3).
//!
//! Provides:
//! - [`ReconnectBackoff`]: unified capped exponential backoff (~60 s outage recovery window).
//! - [`MediaHealthDecision`] & [`evaluate_webrtc_health`]: detects ICE disconnects (>4 s) and
//!   total UDP RX blackouts (>10 s) so any WebRTC backend can rebuild media in-place without
//!   disrupting the GTK4 UI.
//! - [`ResilientOutboundPump`]: lock-free `tokio::sync::watch`-backed outbound media router that
//!   lets backends hot-swap dead WebRTC PeerConnections while keeping a single stable channel open
//!   to GStreamer mic/camera/screen-share senders.

use conflux_media::webrtc::{WebRtcHandle, WebRtcOutboundSample};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

/// Default reconnect schedule (~60 seconds total recovery window across 15 attempts).
pub const RECONNECT_BACKOFFS_MS: [u64; 15] = [
    250, 500, 1000, 1500, 2000, 3000, 4000, 5000, 5000, 5000, 5000, 5000, 5000, 5000, 5000,
];

/// Recommended WebSocket Ping interval for half-open TCP detection.
pub const WS_PING_INTERVAL: Duration = Duration::from_secs(15);

/// Maximum WebSocket silence duration before treating a socket as dead/half-open.
pub const WS_DEAD_SILENCE_TIMEOUT: Duration = Duration::from_secs(35);

/// Capped exponential backoff gate for repeated in-place media rebuild attempts.
#[derive(Debug, Clone)]
pub struct ReconnectBackoff {
    current_secs: u64,
    max_secs: u64,
    next_allowed: Instant,
}

impl ReconnectBackoff {
    pub fn new(initial_secs: u64, max_secs: u64) -> Self {
        Self {
            current_secs: initial_secs.max(1),
            max_secs: max_secs.max(initial_secs.max(1)),
            next_allowed: Instant::now(),
        }
    }

    pub fn is_ready(&self) -> bool {
        Instant::now() >= self.next_allowed
    }

    pub fn record_success(&mut self) {
        self.current_secs = 1;
        self.next_allowed = Instant::now();
    }

    pub fn record_failure(&mut self) {
        self.next_allowed = Instant::now() + Duration::from_secs(self.current_secs);
        self.current_secs = (self.current_secs * 2).min(self.max_secs);
    }
}

/// Result of inspecting a running [`WebRtcHandle`]'s ICE & UDP RX liveness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaHealthDecision {
    Healthy,
    NeedRebuild { reason: &'static str },
}

/// Evaluates whether a running WebRTC peer has suffered an unrecoverable ICE disconnect (>4 s)
/// or silent UDP media blackout (>10 s after packets were previously flowing).
pub fn evaluate_webrtc_health(
    handle: &WebRtcHandle,
    ice_disconnected_since: &mut Option<Instant>,
    ice_disconnect_grace: Duration,
    udp_blackout_timeout: Duration,
) -> MediaHealthDecision {
    if handle.is_ice_disconnected() {
        let since = *ice_disconnected_since.get_or_insert_with(Instant::now);
        if since.elapsed() >= ice_disconnect_grace {
            return MediaHealthDecision::NeedRebuild {
                reason: "WebRTC ICE disconnected >4s",
            };
        }
        return MediaHealthDecision::Healthy;
    }
    *ice_disconnected_since = None;
    if handle.is_connected() && handle.idle_rx_ms() >= udp_blackout_timeout.as_millis() as u64 {
        return MediaHealthDecision::NeedRebuild {
            reason: "WebRTC UDP blackout >10s (no inbound packets)",
        };
    }
    MediaHealthDecision::Healthy
}

/// Lock-free outbound media pump backed by a `tokio::sync::watch` channel.
///
/// Backends hand `bridge_tx()` once to `ConferenceMediaBridge` (so GStreamer pipelines never have
/// to restart on network drops) and call `swap_sink(Some(new_peer.outbound_tx))` whenever an
/// underlying WebRTC PeerConnection is rebuilt in-place.
pub struct ResilientOutboundPump {
    bridge_tx: mpsc::Sender<WebRtcOutboundSample>,
    sink_tx: watch::Sender<Option<mpsc::Sender<WebRtcOutboundSample>>>,
    task: tokio::task::JoinHandle<()>,
}

impl ResilientOutboundPump {
    pub fn spawn(initial_sink: Option<mpsc::Sender<WebRtcOutboundSample>>) -> Self {
        let (bridge_tx, mut bridge_rx) = mpsc::channel::<WebRtcOutboundSample>(128);
        let (sink_tx, mut sink_rx) = watch::channel(initial_sink);
        let task = tokio::spawn(async move {
            let mut active_tx = sink_rx.borrow().clone();
            loop {
                tokio::select! {
                    biased;
                    changed = sink_rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        active_tx = sink_rx.borrow_and_update().clone();
                    }
                    maybe_sample = bridge_rx.recv() => {
                        let Some(sample) = maybe_sample else {
                            break;
                        };
                        if let Some(ref tx) = active_tx {
                            let _ = tx.try_send(sample);
                        }
                    }
                }
            }
        });
        Self {
            bridge_tx,
            sink_tx,
            task,
        }
    }

    pub fn bridge_tx(&self) -> mpsc::Sender<WebRtcOutboundSample> {
        self.bridge_tx.clone()
    }

    pub fn sink_handle(&self) -> watch::Sender<Option<mpsc::Sender<WebRtcOutboundSample>>> {
        self.sink_tx.clone()
    }

    pub fn swap_sink(&self, next: Option<mpsc::Sender<WebRtcOutboundSample>>) {
        let _ = self.sink_tx.send(next);
    }

    pub fn abort(&self) {
        self.task.abort();
    }
}

impl Drop for ResilientOutboundPump {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn resilient_outbound_pump_hot_swaps_sinks_without_dropping_bridge_channel() {
        let (tx1, mut rx1) = mpsc::channel::<WebRtcOutboundSample>(8);
        let (tx2, mut rx2) = mpsc::channel::<WebRtcOutboundSample>(8);
        let pump = ResilientOutboundPump::spawn(Some(tx1));
        let bridge_tx = pump.bridge_tx();

        bridge_tx
            .send(WebRtcOutboundSample::audio(vec![1, 2, 3], 20))
            .await
            .unwrap();
        let s1 = tokio::time::timeout(Duration::from_secs(1), rx1.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(s1.data.as_ref(), &[1, 2, 3]);

        // Hot-swap to new peer sink transparently!
        pump.swap_sink(Some(tx2));
        tokio::time::sleep(Duration::from_millis(20)).await;

        bridge_tx
            .send(WebRtcOutboundSample::audio(vec![4, 5, 6], 20))
            .await
            .unwrap();
        let s2 = tokio::time::timeout(Duration::from_secs(1), rx2.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(s2.data.as_ref(), &[4, 5, 6]);
        pump.abort();
    }

    #[test]
    fn reconnect_backoff_doubles_caps_and_resets_cleanly() {
        let mut bo = ReconnectBackoff::new(1, 6);
        assert!(bo.is_ready());
        bo.record_failure();
        assert_eq!(bo.current_secs, 2);
        bo.record_failure();
        assert_eq!(bo.current_secs, 4);
        bo.record_failure();
        assert_eq!(bo.current_secs, 6);
        bo.record_failure();
        assert_eq!(bo.current_secs, 6);
        bo.record_success();
        assert_eq!(bo.current_secs, 1);
        assert!(bo.is_ready());
    }
}
