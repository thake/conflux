//! Protocol-agnostic headless video-loop bot swarm for `conflux-cli`.
//!
//! Uses `conflux_core::default_registry()`, `MeetingBackend::set_webrtc_media_mode(PublishOnly)`,
//! and `MeetingBackend::start_webrtc_media_with_mode(PublishOnly)` so a single lightweight native
//! process can populate any WebRTC conferencing protocol supported by Conflux using pre-encoded
//! multi-resolution VP8 IVF ladders with zero video re-encoding, zero per-frame allocations in
//! the 30 Hz transmit loop, and zero browser tabs.

use crate::ivf::{ClipLadder, IvfError, parse_resolution};
use crate::ivf_io::{collect_clip_paths, generate_demo_clips_async, load_clip_ladders_async};
use conflux_cli::default_registry;
use conflux_core::protocol::redact_url_secrets;
use conflux_core::{
    ConferenceEvent, ConferenceState, CoreError, MeetingBackend, ProtocolRegistry,
    WebRtcBridgeStatus, WebRtcMediaCommand, WebRtcMediaMode,
};
use conflux_media::webrtc::{WebRtcMediaKind, WebRtcOutboundSample};
use conflux_media::{
    CameraResolutionPreset, SIMULCAST_MASK_F, SIMULCAST_MASK_H, SIMULCAST_MASK_Q, VideoCodec,
    VideoQualityTier,
};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use thiserror::Error;
use tokio::sync::broadcast;

const DEFAULT_BOT_NAMES: &[&str] = &[
    "Anna Weber",
    "Ben Fischer",
    "Clara Meyer",
    "David Klein",
    "Elena Braun",
    "Felix Wagner",
    "Greta Hoffmann",
    "Hugo Becker",
    "Ina Richter",
    "Jonas Wolf",
    "Klara Neumann",
    "Lukas Schwarz",
    "Mia Zimmermann",
    "Noah Krüger",
    "Olivia Hartmann",
    "Paul Lange",
    "Quinn Werner",
    "Rosa Schmitt",
];

/// Typed error domain for `conflux-cli bots`.
#[derive(Debug, Error)]
pub enum BotError {
    #[error("invalid participant entry (expected `Name=URL`): {0}")]
    InvalidParticipantSpec(String),
    #[error(
        "no bot targets configured (pass --url, --participant Name=URL, or --participants-file)"
    )]
    NoTargets,
    #[error("--auto-generate-clips requires --clips-dir <DIR>")]
    MissingClipsDirForGenerate,
    #[error("read participants source {source_name}: {source}")]
    ReadParticipants {
        source_name: String,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Ivf(#[from] IvfError),
    #[error("{bot}: detect/join backend failed: {source}")]
    Backend {
        bot: String,
        #[source]
        source: CoreError,
    },
    #[error("{bot}: timed out waiting for {stage} ({proto})")]
    Timeout {
        bot: String,
        proto: &'static str,
        stage: &'static str,
    },
    #[error("{bot}: meeting failed/denied ({proto}): {reason}")]
    JoinRejected {
        bot: String,
        proto: &'static str,
        reason: String,
    },
    #[error("{bot}: protocol `{proto}` does not support WebRTC media bridges")]
    UnsupportedWebRtc { bot: String, proto: &'static str },
    #[error("{bot}: WebRTC media command channel closed")]
    CommandChannelClosed { bot: String },
    #[error("no bots connected successfully")]
    NoneConnected,
    #[error("media subsystem init failed: {0}")]
    MediaInit(String),
    #[error("signal handler setup failed: {0}")]
    Signal(#[source] std::io::Error),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotTarget {
    pub name: String,
    pub url: String,
}

pub struct BotsConfig {
    pub url: Option<String>,
    pub count: usize,
    pub names: Vec<String>,
    pub participants: Vec<String>,
    pub participants_file: Option<PathBuf>,
    pub clips_dir: Option<PathBuf>,
    pub clips: Vec<PathBuf>,
    pub auto_generate_clips: bool,
    pub generate_count: usize,
    pub generate_duration_secs: u32,
    pub generate_resolutions: Vec<String>,
    pub generate_fps: u32,
    pub max_height: u32,
    pub batch_size: usize,
    pub join_timeout_secs: u64,
    pub unmuted: bool,
}

/// Parses a single `Display Name=https://...` participant line.
pub fn parse_participant_spec(line: &str) -> Result<BotTarget, BotError> {
    let trimmed = line.trim();
    let Some((name, url)) = trimmed.split_once('=') else {
        return Err(BotError::InvalidParticipantSpec(redact_url_secrets(
            trimmed,
        )));
    };
    let name = name.trim();
    let url = url.trim();
    if name.is_empty() || url.is_empty() {
        return Err(BotError::InvalidParticipantSpec(redact_url_secrets(
            trimmed,
        )));
    }
    Ok(BotTarget {
        name: name.to_string(),
        url: url.to_string(),
    })
}

/// Parses multi-line participant specs, skipping blank lines and `#` comments.
pub fn parse_participants_text(content: &str) -> Result<Vec<BotTarget>, BotError> {
    let mut out = Vec::new();
    for raw in content.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        out.push(parse_participant_spec(trimmed)?);
    }
    Ok(out)
}

/// Pure target resolver operating on in-memory CLI arguments and optional file text.
pub fn resolve_bot_targets_pure(
    url: Option<&str>,
    count: usize,
    names: &[String],
    participant_specs: &[String],
    participants_text: Option<&str>,
) -> Result<Vec<BotTarget>, BotError> {
    let mut targets = Vec::new();
    for spec in participant_specs {
        targets.push(parse_participant_spec(spec)?);
    }
    if let Some(text) = participants_text {
        targets.extend(parse_participants_text(text)?);
    }
    if let Some(shared_url) = url {
        let total = if !names.is_empty() {
            names.len()
        } else {
            count.max(1)
        };
        for i in 0..total {
            let name = if let Some(custom) = names.get(i) {
                custom.trim().to_string()
            } else if let Some(&preset) = DEFAULT_BOT_NAMES.get(i) {
                preset.to_string()
            } else {
                format!("Bot {}", i + 1)
            };
            targets.push(BotTarget {
                name,
                url: shared_url.to_string(),
            });
        }
    }
    if targets.is_empty() {
        return Err(BotError::NoTargets);
    }
    Ok(targets)
}

fn read_participants_source(path: &Path) -> Result<String, BotError> {
    if path == Path::new("-") {
        let mut s = String::new();
        std::io::stdin()
            .read_to_string(&mut s)
            .map_err(|source| BotError::ReadParticipants {
                source_name: "stdin".into(),
                source,
            })?;
        Ok(s)
    } else {
        std::fs::read_to_string(path).map_err(|source| BotError::ReadParticipants {
            source_name: path.display().to_string(),
            source,
        })
    }
}

/// Computes the active simulcast RID bitmask (`SIMULCAST_MASK_Q/H/F`) for the SDP-negotiated RIDs
/// and SFU `SubscribedQualityUpdate` mask with zero heap allocations. Always keeps at least the
/// lowest negotiated standard layer active so late subscribers have an immediate base layer.
pub fn active_simulcast_mask(negotiated: &[String], sfu_mask: u8) -> u8 {
    let mut negotiated_bits = 0u8;
    for rid in negotiated {
        negotiated_bits |= rid_to_bit(rid);
    }
    if negotiated_bits == 0 {
        return 0;
    }
    let active = negotiated_bits & sfu_mask;
    if active != 0 {
        return active;
    }
    // Fallback to the lowest negotiated layer (`q` < `h` < `f`).
    for bit in [SIMULCAST_MASK_Q, SIMULCAST_MASK_H, SIMULCAST_MASK_F] {
        if (negotiated_bits & bit) != 0 {
            return bit;
        }
    }
    0
}

fn rid_to_bit(rid: &str) -> u8 {
    match rid {
        "q" => SIMULCAST_MASK_Q,
        "h" => SIMULCAST_MASK_H,
        "f" => SIMULCAST_MASK_F,
        _ => 0,
    }
}

/// Computes the effective height ceiling combining an optional user `--max-height` cap and the
/// backend's live `AdaptiveVideoQuality::external_max_height()`.
pub fn effective_height_cap(cli_max_height: u32, backend_max_height: u32) -> u32 {
    match (cli_max_height, backend_max_height) {
        (0, b) => b,
        (c, 0) => c,
        (c, b) => c.min(b),
    }
}

/// Output of one pure 30 Hz frame tick from [`BotStreamStepper`].
pub struct StepTickOutput {
    pub samples: Vec<WebRtcOutboundSample>,
    /// Populated when single-stream resolution switches dynamically (`Some((width, height))`).
    pub adapted_single_resolution: Option<(u32, u32)>,
}

/// Pure, allocation-free-on-hot-path frame cursor & adaptive quality stepper for one bot.
///
/// Tracks 3 simulcast RID cursors in a fixed `[Option<usize>; 3]` array and active layers in a
/// `u8` bitmask (`SIMULCAST_MASK_Q/H/F`), sharing immutable `Arc<[u8]>` frames with zero copies.
pub struct BotStreamStepper {
    ladder: Arc<ClipLadder>,
    bot_idx: usize,
    cli_max_height: u32,
    ticks_per_frame: u64,
    frame_ms: u32,
    pts_90k: u64,
    single_cursor: usize,
    last_single_height: u32,
    rid_cursors: [Option<usize>; 3],
    prev_active_mask: u8,
}

impl BotStreamStepper {
    pub fn new(ladder: Arc<ClipLadder>, bot_idx: usize, cli_max_height: u32) -> Self {
        let base_fps = ladder.fps().max(5);
        let single_cursor = ladder.lowest().staggered_start_index(bot_idx);
        Self {
            ladder,
            bot_idx,
            cli_max_height,
            ticks_per_frame: 90_000 / u64::from(base_fps),
            frame_ms: (1000 / base_fps).max(1),
            pts_90k: 0,
            single_cursor,
            last_single_height: 0,
            rid_cursors: [None; 3],
            prev_active_mask: 0,
        }
    }

    /// Advances one frame tick given the current negotiated RIDs, SFU mask, PLI flag,
    /// backend height cap, and BWE tier.
    pub fn step(
        &mut self,
        negotiated_rids: &[String],
        sfu_mask: u8,
        pli: bool,
        backend_max_height: u32,
        tier: VideoQualityTier,
    ) -> StepTickOutput {
        let active_mask = active_simulcast_mask(negotiated_rids, sfu_mask);
        let mut samples = Vec::with_capacity(if active_mask == 0 { 1 } else { 3 });
        let mut adapted_single_resolution = None;

        if active_mask == 0 {
            let cap_h = effective_height_cap(self.cli_max_height, backend_max_height);
            let rung = self.ladder.rung_for_constraints(cap_h, tier);
            let frame_count = rung.frame_count();
            if rung.height() != self.last_single_height {
                if self.last_single_height != 0 {
                    adapted_single_resolution = Some((rung.width(), rung.height()));
                }
                self.last_single_height = rung.height();
                self.single_cursor = rung.next_keyframe_index(self.single_cursor % frame_count);
            } else if pli {
                self.single_cursor = rung.next_keyframe_index(self.single_cursor % frame_count);
            } else {
                self.single_cursor %= frame_count;
            }
            samples.push(WebRtcOutboundSample::video_with_pts(
                WebRtcMediaKind::Video,
                VideoCodec::Vp8,
                rung.frame_arc(self.single_cursor),
                self.frame_ms,
                self.pts_90k,
            ));
            self.single_cursor = (self.single_cursor + 1) % frame_count;
            self.prev_active_mask = 0;
        } else {
            const LAYERS: [(usize, u8, &str); 3] = [
                (0, SIMULCAST_MASK_Q, "q"),
                (1, SIMULCAST_MASK_H, "h"),
                (2, SIMULCAST_MASK_F, "f"),
            ];
            for (slot, bit, rid) in LAYERS {
                if (active_mask & bit) == 0 {
                    continue;
                }
                let rung = self.ladder.rung_for_rid(rid);
                let frame_count = rung.frame_count();
                let newly_activated = (self.prev_active_mask & bit) == 0;
                let cursor = self.rid_cursors[slot]
                    .get_or_insert_with(|| rung.staggered_start_index(self.bot_idx));
                if newly_activated || pli {
                    *cursor = rung.next_keyframe_index(*cursor % frame_count);
                } else {
                    *cursor %= frame_count;
                }
                samples.push(WebRtcOutboundSample::video_with_rid_and_pts(
                    WebRtcMediaKind::Video,
                    VideoCodec::Vp8,
                    rid,
                    rung.frame_arc(*cursor),
                    self.frame_ms,
                    self.pts_90k,
                ));
                *cursor = (*cursor + 1) % frame_count;
            }
            self.prev_active_mask = active_mask;
        }

        self.pts_90k = self.pts_90k.wrapping_add(self.ticks_per_frame);
        StepTickOutput {
            samples,
            adapted_single_resolution,
        }
    }
}

struct RunningBot {
    backend: Box<dyn MeetingBackend>,
    cmd_tx: tokio::sync::mpsc::Sender<WebRtcMediaCommand>,
    tx_task: tokio::task::JoinHandle<()>,
}

impl Drop for RunningBot {
    fn drop(&mut self) {
        self.tx_task.abort();
    }
}

#[allow(clippy::too_many_arguments)]
async fn spawn_single_bot(
    registry: Arc<ProtocolRegistry>,
    idx: usize,
    target: BotTarget,
    ladder: Arc<ClipLadder>,
    max_height: u32,
    join_timeout: Duration,
    unmuted: bool,
    shutdown: Arc<AtomicBool>,
) -> Result<RunningBot, BotError> {
    let mut backend = registry
        .create_backend_for_url(&target.url)
        .map_err(|source| BotError::Backend {
            bot: target.name.clone(),
            source,
        })?;
    let proto = backend.protocol_id();
    // Configure PublishOnly BEFORE join() so protocols that connect their SFU during join
    // (LiveKit Meet, MatrixRTC) avoid subscribing to N×N remote video tracks.
    backend.set_webrtc_media_mode(WebRtcMediaMode::PublishOnly);

    let mut ev_rx = backend.subscribe();
    backend
        .join(&target.url, &target.name)
        .await
        .map_err(|source| BotError::Backend {
            bot: target.name.clone(),
            source,
        })?;

    tokio::time::timeout(join_timeout, async {
        loop {
            match ev_rx.recv().await {
                Ok(ConferenceEvent::StateChanged(ConferenceState::Connected)) => return Ok(()),
                Ok(ConferenceEvent::StateChanged(ConferenceState::Failed(reason))) => {
                    return Err(BotError::JoinRejected {
                        bot: target.name.clone(),
                        proto,
                        reason,
                    });
                }
                Ok(ConferenceEvent::StateChanged(ConferenceState::Denied { reason })) => {
                    return Err(BotError::JoinRejected {
                        bot: target.name.clone(),
                        proto,
                        reason: format!("denied from lobby: {reason}"),
                    });
                }
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => {
                    return Err(BotError::JoinRejected {
                        bot: target.name.clone(),
                        proto,
                        reason: "event channel closed before Connected".into(),
                    });
                }
            }
        }
    })
    .await
    .map_err(|_| BotError::Timeout {
        bot: target.name.clone(),
        proto,
        stage: "Connected",
    })??;

    // Wait for async media bridge metadata (e.g. BBB GraphQL media_bridges) using the typed
    // WebRtcBridgeStatus boundary rather than string-matching protocol IDs.
    let bridge = tokio::time::timeout(join_timeout, async {
        loop {
            match backend
                .start_webrtc_media_with_mode(WebRtcMediaMode::PublishOnly)
                .await
            {
                Ok(WebRtcBridgeStatus::Ready(bridge)) => return Ok(bridge),
                Ok(WebRtcBridgeStatus::PendingMetadata) => {
                    match tokio::time::timeout(Duration::from_millis(120), ev_rx.recv()).await {
                        Ok(Ok(ConferenceEvent::StateChanged(
                            ConferenceState::Failed(reason) | ConferenceState::Denied { reason },
                        ))) => {
                            return Err(BotError::JoinRejected {
                                bot: target.name.clone(),
                                proto,
                                reason,
                            });
                        }
                        Ok(Ok(ConferenceEvent::StateChanged(ConferenceState::Left))) => {
                            return Err(BotError::JoinRejected {
                                bot: target.name.clone(),
                                proto,
                                reason: "meeting ended while awaiting media metadata".into(),
                            });
                        }
                        _ => {}
                    }
                }
                Ok(WebRtcBridgeStatus::Unsupported) => {
                    return Err(BotError::UnsupportedWebRtc {
                        bot: target.name.clone(),
                        proto,
                    });
                }
                Err(source) => {
                    return Err(BotError::Backend {
                        bot: target.name.clone(),
                        source,
                    });
                }
            }
        }
    })
    .await
    .map_err(|_| BotError::Timeout {
        bot: target.name.clone(),
        proto,
        stage: "WebRTC media bridge metadata",
    })??;

    let top_rung = ladder.rung_for_constraints(max_height, VideoQualityTier::High);
    bridge
        .cmd_tx
        .send(WebRtcMediaCommand::SetMicMuted(!unmuted))
        .await
        .map_err(|_| BotError::CommandChannelClosed {
            bot: target.name.clone(),
        })?;
    bridge
        .cmd_tx
        .send(WebRtcMediaCommand::SetCameraActive {
            active: true,
            width: top_rung.width(),
            height: top_rung.height(),
        })
        .await
        .map_err(|_| BotError::CommandChannelClosed {
            bot: target.name.clone(),
        })?;

    let outbound_tx = bridge.outbound_tx;
    let keyframe_flag = bridge.keyframe_requested;
    let quality = bridge.quality;
    let negotiated_rids_rx = bridge.negotiated_simulcast_rids;
    let negotiated_codec_rx = bridge.negotiated_video_codec;
    let sfu_mask = bridge.sfu_subscribed_simulcast_mask;
    let ladder_loop = Arc::clone(&ladder);
    let bot_name = target.name.clone();
    let shutdown_loop = Arc::clone(&shutdown);

    let tx_task = tokio::spawn(async move {
        let base_fps = ladder_loop.fps().max(5);
        let mut ticker =
            tokio::time::interval(Duration::from_micros(1_000_000 / u64::from(base_fps)));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut warned_codec = false;
        let mut stepper = BotStreamStepper::new(Arc::clone(&ladder_loop), idx, max_height);

        while !shutdown_loop.load(Ordering::Relaxed) {
            ticker.tick().await;
            let codec = *negotiated_codec_rx.borrow();
            if codec != VideoCodec::Vp8 && !warned_codec {
                warned_codec = true;
                eprintln!(
                    "[conflux-cli bots] WARN {bot_name}: server negotiated {codec:?} while looping VP8 IVF ladder `{}`",
                    ladder_loop.stem()
                );
            }
            let pli =
                keyframe_flag.swap(false, Ordering::Relaxed) || quality.take_keyframe_request();
            let tick = {
                // Borrow watch channel in-place without cloning Vec<String> every frame.
                let rids = negotiated_rids_rx.borrow();
                stepper.step(
                    &rids,
                    sfu_mask.load(Ordering::Relaxed),
                    pli,
                    quality.external_max_height(),
                    quality.tier(),
                )
            };
            if let Some((w, h)) = tick.adapted_single_resolution {
                println!(
                    "[bots] {:<18} adapted resolution -> {w}x{h} @ {} fps (cap_h={}, tier={:?})",
                    bot_name,
                    base_fps,
                    effective_height_cap(max_height, quality.external_max_height()),
                    quality.tier(),
                );
            }
            for sample in tick.samples {
                if let Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) =
                    outbound_tx.try_send(sample)
                {
                    return;
                }
            }
        }
    });

    println!(
        "[bots] #{:02} {:<18} ({proto}) -> {} [{}] (url={})",
        idx + 1,
        target.name,
        ladder.stem(),
        ladder.summary(),
        redact_url_secrets(&target.url),
    );

    Ok(RunningBot {
        backend,
        cmd_tx: bridge.cmd_tx,
        tx_task,
    })
}

pub async fn run_bots(cfg: BotsConfig) -> Result<(), BotError> {
    conflux_media::init().map_err(|e| BotError::MediaInit(e.to_string()))?;
    conflux_media::hwaccel::force_disable_hw_accel();

    let participants_text = cfg
        .participants_file
        .as_deref()
        .map(read_participants_source)
        .transpose()?;
    let targets = resolve_bot_targets_pure(
        cfg.url.as_deref(),
        cfg.count,
        &cfg.names,
        &cfg.participants,
        participants_text.as_deref(),
    )?;

    if cfg.auto_generate_clips {
        let existing = collect_clip_paths(cfg.clips_dir.as_deref(), &cfg.clips).unwrap_or_default();
        if existing.is_empty() {
            let out_dir = cfg
                .clips_dir
                .clone()
                .ok_or(BotError::MissingClipsDirForGenerate)?;
            let parsed_res: Vec<(u32, u32)> = cfg
                .generate_resolutions
                .iter()
                .map(|s| parse_resolution(s))
                .collect::<Result<Vec<_>, _>>()?;
            println!(
                "[bots] Generating {} procedural {}s VP8 IVF clip ladders ({:?} @ {} fps) into {} ...",
                cfg.generate_count,
                cfg.generate_duration_secs,
                parsed_res,
                cfg.generate_fps,
                out_dir.display()
            );
            generate_demo_clips_async(
                out_dir,
                cfg.generate_count,
                cfg.generate_duration_secs,
                parsed_res,
                cfg.generate_fps,
            )
            .await?;
        }
    }

    let ladders = load_clip_ladders_async(cfg.clips_dir.clone(), cfg.clips.clone()).await?;
    let max_clip_height = ladders
        .iter()
        .map(|l| l.highest().height())
        .max()
        .unwrap_or(720);
    let preset = if max_clip_height >= 1080 {
        CameraResolutionPreset::P1080
    } else if max_clip_height >= 720 {
        CameraResolutionPreset::P720
    } else if max_clip_height >= 360 {
        CameraResolutionPreset::P480
    } else {
        CameraResolutionPreset::P360
    };
    conflux_media::set_camera_resolution_preset(preset);

    for l in &ladders {
        println!(
            "[bots] Loaded ladder `{}`: {} ({} rung(s))",
            l.stem(),
            l.summary(),
            l.rung_count()
        );
    }

    let registry = Arc::new(default_registry());
    let shutdown = Arc::new(AtomicBool::new(false));
    let batch_size = cfg.batch_size.max(1);
    let join_timeout = Duration::from_secs(cfg.join_timeout_secs.max(3));
    let mut active = Vec::new();

    for batch_start in (0..targets.len()).step_by(batch_size) {
        let batch_end = (batch_start + batch_size).min(targets.len());
        let mut futs = Vec::new();
        for idx in batch_start..batch_end {
            let reg = Arc::clone(&registry);
            let target = targets[idx].clone();
            let ladder = Arc::clone(&ladders[idx % ladders.len()]);
            let sd = Arc::clone(&shutdown);
            let unmuted = cfg.unmuted;
            let max_h = cfg.max_height;
            futs.push(tokio::spawn(async move {
                spawn_single_bot(reg, idx, target, ladder, max_h, join_timeout, unmuted, sd).await
            }));
        }
        for fut in futs {
            match fut.await {
                Ok(Ok(bot)) => active.push(bot),
                Ok(Err(e)) => eprintln!("[bots] ERROR: {e}"),
                Err(e) => eprintln!("[bots] TASK ERROR: {e}"),
            }
        }
    }

    if active.is_empty() {
        return Err(BotError::NoneConnected);
    }
    println!(
        "[bots] READY: {}/{} bots streaming prerecorded VP8 loops (PID {}). Press Ctrl-C to leave cleanly.",
        active.len(),
        targets.len(),
        std::process::id()
    );

    #[cfg(unix)]
    {
        let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .map_err(BotError::Signal)?;
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = sigterm.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }

    println!("[bots] Shutting down {} bots cleanly...", active.len());
    shutdown.store(true, Ordering::Relaxed);
    let mut leave_tasks = tokio::task::JoinSet::new();
    for mut bot in active {
        bot.tx_task.abort();
        leave_tasks.spawn(async move {
            let _ = bot.cmd_tx.send(WebRtcMediaCommand::Close).await;
            let _ = tokio::time::timeout(Duration::from_secs(2), bot.backend.leave()).await;
        });
    }
    while leave_tasks.join_next().await.is_some() {}
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ivf::{group_into_ladders, parse_ivf_bytes};

    fn test_ladder() -> Arc<ClipLadder> {
        // 4 frames: keyframe at 0 and 2, interframes at 1 and 3.
        let kf0: &[u8] = &[0x10, 0xA0, 0x00];
        let p1: &[u8] = &[0x11, 0xA1, 0x00];
        let kf2: &[u8] = &[0x30, 0xA2, 0x00];
        let p3: &[u8] = &[0x11, 0xA3, 0x00];
        let mk = |w: u16, h: u16, tag: u8| {
            let mut buf = Vec::new();
            buf.extend_from_slice(b"DKIF");
            buf.extend_from_slice(&0u16.to_le_bytes());
            buf.extend_from_slice(&32u16.to_le_bytes());
            buf.extend_from_slice(b"VP80");
            buf.extend_from_slice(&w.to_le_bytes());
            buf.extend_from_slice(&h.to_le_bytes());
            buf.extend_from_slice(&30u32.to_le_bytes());
            buf.extend_from_slice(&1u32.to_le_bytes());
            buf.extend_from_slice(&4u32.to_le_bytes());
            buf.extend_from_slice(&0u32.to_le_bytes());
            for (i, f) in [kf0, p1, kf2, p3].into_iter().enumerate() {
                let mut v = f.to_vec();
                v[2] = tag;
                buf.extend_from_slice(&(v.len() as u32).to_le_bytes());
                buf.extend_from_slice(&(i as u64).to_le_bytes());
                buf.extend_from_slice(&v);
            }
            Arc::new(parse_ivf_bytes(format!("clip_1_{w}x{h}.ivf"), &buf).unwrap())
        };
        group_into_ladders(vec![mk(320, 180, 1), mk(640, 360, 2), mk(1280, 720, 3)])
            .unwrap()
            .pop()
            .unwrap()
    }

    #[test]
    fn parses_participant_specs_and_skips_comments() {
        let text = "\n# Demo participants\nAnna Weber=https://meet.example/room?token=abc\n  \nBen Fischer = https://meet.example/room?token=def \n";
        let list = parse_participants_text(text).expect("valid participant list");
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name, "Anna Weber");
        assert_eq!(list[0].url, "https://meet.example/room?token=abc");
        assert_eq!(list[1].name, "Ben Fischer");
        assert_eq!(list[1].url, "https://meet.example/room?token=def");
        assert!(parse_participant_spec("missing-equals").is_err());
        assert!(parse_participant_spec("=https://meet.example/room").is_err());
    }

    #[test]
    fn resolves_shared_url_with_default_and_custom_names() {
        let bots = resolve_bot_targets_pure(Some("https://jitsi.example/room"), 3, &[], &[], None)
            .expect("resolve defaults");
        assert_eq!(bots.len(), 3);
        assert_eq!(bots[0].name, "Anna Weber");
        assert_eq!(bots[2].name, "Clara Meyer");

        let custom = resolve_bot_targets_pure(
            Some("https://jitsi.example/room"),
            10,
            &["Alice".into(), "Bob".into()],
            &[],
            None,
        )
        .expect("resolve custom names");
        assert_eq!(custom.len(), 2);
        assert_eq!(custom[0].name, "Alice");
        assert_eq!(custom[1].name, "Bob");
    }

    #[test]
    fn filters_simulcast_mask_with_base_fallback() {
        let rids = vec!["q".to_string(), "h".to_string(), "f".to_string()];
        assert_eq!(
            active_simulcast_mask(&rids, SIMULCAST_MASK_Q | SIMULCAST_MASK_H),
            SIMULCAST_MASK_Q | SIMULCAST_MASK_H
        );
        assert_eq!(active_simulcast_mask(&rids, 0), SIMULCAST_MASK_Q);
        assert_eq!(active_simulcast_mask(&[], SIMULCAST_MASK_Q), 0);
    }

    #[test]
    fn combines_cli_and_backend_height_caps() {
        assert_eq!(effective_height_cap(0, 0), 0);
        assert_eq!(effective_height_cap(360, 0), 360);
        assert_eq!(effective_height_cap(0, 720), 720);
        assert_eq!(effective_height_cap(720, 360), 360);
        assert_eq!(effective_height_cap(360, 720), 360);
    }

    #[test]
    fn stepper_adapts_single_stream_snaps_keyframes_and_activates_simulcast_rids() {
        let ladder = test_ladder();
        let mut stepper = BotStreamStepper::new(ladder, 0, 0);

        // Single-stream tick 1 at uncapped High -> 720p (tag 3), starts on keyframe (bit 0 == 0).
        let t1 = stepper.step(&[], 0, false, 0, VideoQualityTier::High);
        assert_eq!(t1.samples.len(), 1);
        assert_eq!(t1.samples[0].data[2], 3);
        assert_eq!(t1.samples[0].data[0] & 0x01, 0);
        assert_eq!(t1.adapted_single_resolution, None);

        // Single-stream tick 2 -> interframe at 720p.
        let t2 = stepper.step(&[], 0, false, 0, VideoQualityTier::High);
        assert_eq!(t2.samples[0].data[2], 3);
        assert_eq!(t2.samples[0].data[0] & 0x01, 1);

        // Server enforces 240p cap -> adapts down to 320x180 (tag 1) and snaps to keyframe!
        let t3 = stepper.step(&[], 0, false, 240, VideoQualityTier::High);
        assert_eq!(t3.adapted_single_resolution, Some((320, 180)));
        assert_eq!(t3.samples[0].data[2], 1);
        assert_eq!(t3.samples[0].data[0] & 0x01, 0);

        // Simulcast mode with q + h active: emits 2 samples, both starting on keyframes!
        let rids = vec!["q".into(), "h".into(), "f".into()];
        let s1 = stepper.step(
            &rids,
            SIMULCAST_MASK_Q | SIMULCAST_MASK_H,
            false,
            0,
            VideoQualityTier::High,
        );
        assert_eq!(s1.samples.len(), 2);
        assert_eq!(s1.samples[0].rid.as_deref(), Some("q"));
        assert_eq!(s1.samples[0].data[0] & 0x01, 0);
        assert_eq!(s1.samples[1].rid.as_deref(), Some("h"));
        assert_eq!(s1.samples[1].data[0] & 0x01, 0);

        // Next tick activates `f`: `q` & `h` emit interframes, newly-activated `f` snaps to keyframe!
        let s2 = stepper.step(
            &rids,
            SIMULCAST_MASK_Q | SIMULCAST_MASK_H | SIMULCAST_MASK_F,
            false,
            0,
            VideoQualityTier::High,
        );
        assert_eq!(s2.samples.len(), 3);
        assert_eq!(s2.samples[0].data[0] & 0x01, 1);
        assert_eq!(s2.samples[1].data[0] & 0x01, 1);
        assert_eq!(s2.samples[2].rid.as_deref(), Some("f"));
        assert_eq!(s2.samples[2].data[0] & 0x01, 0);
    }
}
