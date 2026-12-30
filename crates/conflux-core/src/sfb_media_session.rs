//! Encapsulated Skype for Business Server 2019 media signaling, ICE, VSR, and application-sharing
//! session state (`SfbMediaSession`).
//!
//! Moves SfB-specific protocol plumbing (`NiceIceSession`, `AppSharingOffer`, `sharer_frame_rx`,
//! `active_video_msis`, `slot_labels`, `av_neg_task`, `av_act_task`, `as_init_task`, `vsr_task`,
//! `vbss_gen`) out of `conflux-ui`'s `AppContext` into `conflux-core`, providing atomic,
//! generation-safe teardown and blocking-thread `libnice` disposal from one place.

use conflux_sfb::{AppSharingOffer, NiceIceSession};
use conflux_sfb_media::RdpFrame;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::{Mutex, mpsc};
use tokio::task::JoinHandle;

/// Channel slot transferring local RDP screen-capture frames into the active SfB X-DATA session.
pub type SharerFrameSlot = Arc<Mutex<Option<(mpsc::Receiver<RdpFrame>, u16, u16)>>>;

/// Unified session handle owning all Skype for Business ICE/SDP/VSR/AppSharing async state.
#[derive(Default)]
pub struct SfbMediaSession {
    pub nice_ice: Arc<Mutex<Option<NiceIceSession>>>,
    pub app_sharing_offer: Arc<Mutex<Option<AppSharingOffer>>>,
    pub sharer_frame_rx: SharerFrameSlot,
    pub active_video_msis: Arc<Mutex<HashMap<u32, String>>>,
    pub slot_labels: Arc<Mutex<HashMap<u32, String>>>,
    pub vsr_task: Arc<Mutex<Option<JoinHandle<()>>>>,
    pub av_neg_task: Arc<std::sync::Mutex<Option<JoinHandle<()>>>>,
    pub av_act_task: Arc<std::sync::Mutex<Option<JoinHandle<()>>>>,
    pub as_init_task: Arc<std::sync::Mutex<Option<JoinHandle<()>>>>,
    pub vbss_gen: Arc<AtomicU64>,
}

impl SfbMediaSession {
    pub fn new() -> Self {
        Self::default()
    }

    /// Aborts any in-flight A/V negotiation, A/V activation, or AppSharing init tasks.
    pub fn abort_sync_tasks(&self) {
        if let Ok(mut g) = self.av_neg_task.lock()
            && let Some(h) = g.take()
        {
            h.abort();
        }
        if let Ok(mut g) = self.av_act_task.lock()
            && let Some(h) = g.take()
        {
            h.abort();
        }
        self.abort_as_init_task();
    }

    /// Aborts any in-flight ApplicationSharing / VbSS initiation task.
    pub fn abort_as_init_task(&self) {
        if let Ok(mut g) = self.as_init_task.lock()
            && let Some(h) = g.take()
        {
            h.abort();
        }
    }

    pub fn replace_av_neg_task(&self, handle: JoinHandle<()>) {
        if let Ok(mut g) = self.av_neg_task.lock()
            && let Some(prev) = g.replace(handle)
        {
            prev.abort();
        }
    }

    pub fn replace_av_act_task(&self, handle: JoinHandle<()>) {
        if let Ok(mut g) = self.av_act_task.lock()
            && let Some(prev) = g.replace(handle)
        {
            prev.abort();
        }
    }

    pub fn replace_as_init_task(&self, handle: JoinHandle<()>) {
        if let Ok(mut g) = self.as_init_task.lock()
            && let Some(prev) = g.replace(handle)
        {
            prev.abort();
        }
    }

    pub fn bump_vbss_gen(&self) -> u64 {
        self.vbss_gen.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn current_vbss_gen(&self) -> u64 {
        self.vbss_gen.load(Ordering::SeqCst)
    }

    /// Resolves the best known display label for a multiplexed SfB gallery video SSRC.
    pub fn resolve_stream_label(&self, ssrc: u32) -> Option<String> {
        self.slot_labels
            .try_lock()
            .ok()
            .and_then(|g| g.get(&ssrc).cloned())
            .or_else(|| {
                self.active_video_msis
                    .try_lock()
                    .ok()
                    .and_then(|g| g.get(&ssrc).cloned())
            })
    }

    /// Tears down active ICE/VSR/AppSharing state if `still_owner()` holds (used on Lobby/Breakout
    /// media teardown without clearing participant MSI labels belonging to a newer session).
    pub async fn teardown_media_if_owner<F>(&self, still_owner: F) -> bool
    where
        F: Fn() -> bool,
    {
        {
            let mut g = self.vsr_task.lock().await;
            if !still_owner() {
                return false;
            }
            if let Some(h) = g.take() {
                h.abort();
            }
        }
        let taken_nice = {
            let mut g = self.nice_ice.lock().await;
            if !still_owner() {
                return false;
            }
            g.take()
        };
        if let Some(nice) = taken_nice {
            let _ = tokio::task::spawn_blocking(move || drop(nice)).await;
        }
        {
            let mut g = self.app_sharing_offer.lock().await;
            if !still_owner() {
                return false;
            }
            *g = None;
        }
        true
    }

    /// Full generation-gated cleanup of all SfB media tasks, ICE agents, AppSharing offers,
    /// and multiplexed MSI/slot label maps on session exit or leave.
    pub async fn cleanup_session_if_owner<F>(&self, still_owner: F) -> bool
    where
        F: Fn() -> bool,
    {
        if !still_owner() {
            return false;
        }
        for slot in [&self.av_neg_task, &self.av_act_task, &self.as_init_task] {
            if let Ok(mut g) = slot.lock() {
                if !still_owner() {
                    return false;
                }
                if let Some(h) = g.take() {
                    h.abort();
                }
            }
        }
        if !self.teardown_media_if_owner(&still_owner).await {
            return false;
        }
        {
            let mut g = self.sharer_frame_rx.lock().await;
            if !still_owner() {
                return false;
            }
            *g = None;
        }
        {
            let mut g = self.active_video_msis.lock().await;
            if !still_owner() {
                return false;
            }
            g.clear();
        }
        {
            let mut g = self.slot_labels.lock().await;
            if !still_owner() {
                return false;
            }
            g.clear();
        }
        true
    }

    /// Unconditional shutdown used when the application window closes.
    pub async fn shutdown_on_exit(&self) {
        let _ = self.cleanup_session_if_owner(|| true).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cleanup_session_if_owner_aborts_all_tasks_and_respects_stale_owner_guard() {
        let sess = SfbMediaSession::new();
        let t_neg = tokio::spawn(std::future::pending::<()>());
        let t_act = tokio::spawn(std::future::pending::<()>());
        let t_as = tokio::spawn(std::future::pending::<()>());
        let t_vsr = tokio::spawn(std::future::pending::<()>());

        sess.replace_av_neg_task(t_neg);
        sess.replace_av_act_task(t_act);
        sess.replace_as_init_task(t_as);
        *sess.vsr_task.lock().await = Some(t_vsr);
        sess.active_video_msis
            .lock()
            .await
            .insert(101, "Alice".into());
        sess.slot_labels
            .lock()
            .await
            .insert(101, "Alice (HD)".into());

        // Prefers slot_labels over active_video_msis
        assert_eq!(
            sess.resolve_stream_label(101).as_deref(),
            Some("Alice (HD)")
        );

        // Stale caller (`still_owner == false`) must NOT abort tasks or wipe MSI maps
        assert!(!sess.cleanup_session_if_owner(|| false).await);
        assert!(sess.av_neg_task.lock().unwrap().is_some());
        assert!(sess.av_act_task.lock().unwrap().is_some());
        assert!(sess.as_init_task.lock().unwrap().is_some());
        assert!(sess.vsr_task.lock().await.is_some());
        assert_eq!(sess.active_video_msis.lock().await.len(), 1);

        // Current owner (`still_owner == true`) aborts and clears everything atomically
        assert!(sess.cleanup_session_if_owner(|| true).await);
        assert!(sess.av_neg_task.lock().unwrap().is_none());
        assert!(sess.av_act_task.lock().unwrap().is_none());
        assert!(sess.as_init_task.lock().unwrap().is_none());
        assert!(sess.vsr_task.lock().await.is_none());
        assert!(sess.active_video_msis.lock().await.is_empty());
        assert!(sess.slot_labels.lock().await.is_empty());
        assert_eq!(sess.resolve_stream_label(101), None);
    }
}
