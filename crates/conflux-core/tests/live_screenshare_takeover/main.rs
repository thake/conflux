//! Live Screen-Share Presenter Takeover & Concurrent Sharing E2E Suite
//!
//! Exercises mid-share simultaneous takeover / concurrent screen sharing (Peer B starts sharing
//! WHILE Peer A is actively streaming a screen share, without Peer A stopping first) across all
//! 5 locally runnable Docker protocol stacks:
//!   1. BigBlueButton 3.0 (`bbb-webrtc-sfu` / mediasoup) — Single-Presenter takeover & reverse takeover
//!   2. BigBlueButton 4.0 (LiveKit SFU + BBB GraphQL)    — Single-Presenter takeover & reverse takeover
//!   3. Standalone LiveKit (`livekit:v1.13.11`)          — Concurrent multi-sharer SFU + independent stop
//!   4. Jitsi Meet (`JVB` + Jingle `source-add`)         — Concurrent multi-sharer SFU + independent stop
//!   5. MatrixRTC / Element Call (Synapse + LiveKit SFU) — Concurrent multi-sharer SFU + independent stop

#![allow(dead_code, unused_imports)]

use conflux_media::webrtc::{WebRtcInboundSample, WebRtcMediaKind, decode_video_frames_to_png};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

#[cfg(feature = "protocol-bbb")]
mod bbb;
mod sfu_concurrent;

pub(crate) type VideoMap = HashMap<String, (String, Option<String>, Vec<Vec<u8>>)>;

#[derive(Default)]
pub(crate) struct ScreenCollector {
    pub video_by_mid: Mutex<VideoMap>,
    pub total_by_mid: Mutex<HashMap<String, u64>>,
    pub ended_mids: Mutex<HashSet<String>>,
}

impl ScreenCollector {
    pub fn spawn(
        mut rx: tokio::sync::broadcast::Receiver<WebRtcInboundSample>,
    ) -> (Arc<Self>, tokio::task::JoinHandle<()>) {
        let this = Arc::new(Self::default());
        let bg = Arc::clone(&this);
        let task = tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(s) => {
                        let (codec, data) = match s.payload {
                            conflux_media::webrtc::WebRtcInboundPayload::Ended => {
                                bg.ended_mids.lock().await.insert(s.mid.clone());
                                if let Some(l) = s.label {
                                    bg.ended_mids.lock().await.insert(l);
                                }
                                continue;
                            }
                            conflux_media::webrtc::WebRtcInboundPayload::Announced => continue,
                            conflux_media::webrtc::WebRtcInboundPayload::Media {
                                codec,
                                data,
                                ..
                            } => (codec, data),
                        };
                        if matches!(
                            s.kind,
                            WebRtcMediaKind::Video | WebRtcMediaKind::ScreenVideo
                        ) {
                            *bg.total_by_mid
                                .lock()
                                .await
                                .entry(s.mid.clone())
                                .or_insert(0) += 1;
                            let mut map = bg.video_by_mid.lock().await;
                            let entry = map
                                .entry(s.mid.clone())
                                .or_insert_with(|| (codec, s.label.clone(), Vec::new()));
                            if entry.1.is_none() && s.label.is_some() {
                                entry.1 = s.label.clone();
                            }
                            if entry.2.len() < 90 {
                                entry.2.push(data.to_vec());
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
        (this, task)
    }

    pub async fn clear_video(&self) {
        self.video_by_mid.lock().await.clear();
        self.total_by_mid.lock().await.clear();
        self.ended_mids.lock().await.clear();
    }

    pub async fn snapshot_counts(&self) -> HashMap<String, u64> {
        self.total_by_mid.lock().await.clone()
    }

    pub async fn decode_tracks(
        &self,
        out_dir: &Path,
        tag: &str,
    ) -> Vec<(String, Option<String>, u32, u32, usize)> {
        let snap = self.video_by_mid.lock().await.clone();
        let mut out = Vec::new();
        for (idx, (mid, (codec, label, frames))) in snap.iter().enumerate() {
            if frames.is_empty() {
                continue;
            }
            let safe: String = format!("{tag}_{idx}_{mid}")
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '_' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            let png = out_dir.join(format!("{safe}.png"));
            if let Ok((w, h, n, _luma)) = decode_video_frames_to_png(codec, frames, &png)
                && n > 0
                && w > 0
                && h > 0
            {
                out.push((mid.clone(), label.clone(), w, h, n));
            }
        }
        out
    }
}

pub(crate) async fn wait_for<F, Fut>(secs: u64, mut pred: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    while tokio::time::Instant::now() < deadline {
        if pred().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    pred().await
}

pub(crate) fn init_test_env(tag: &str) -> PathBuf {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                "info,conflux_bbb=info,conflux_livekit=info,conflux_jitsi=info,conflux_matrix=info,conflux_core=info,conflux_media=warn".into()
            }),
        )
        .try_init();
    conflux_media::init().expect("GStreamer init");
    let dir = std::env::temp_dir().join(format!("conflux-takeover-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create out_dir");
    dir
}
