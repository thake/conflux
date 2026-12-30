//! Portable desktop notification sound cues and pure-Rust synthesized chime fallback.
//!
//! Resolves XDG desktop sound-theme files honoring user & desktop preferences (`CONFLUX_SOUND_THEME`,
//! KDE `kdeglobals`, GTK `settings.ini`, `XDG_CURRENT_DESKTOP`, and cross-DE fallbacks) and plays
//! them on the user's selected Conflux speaker via GStreamer. If no theme is installed or if
//! decoding a theme file fails (e.g. minimal distros without Ogg/Vorbis plugins or corrupt files),
//! playback automatically falls back to click-free pure-Rust synthesized PCM chimes inside the same
//! rate-limited slot.

use gstreamer as gst;
use gstreamer::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A single note in a polyphonic harmonic notification chime.
#[derive(Debug, Clone, Copy)]
pub struct ChimeNote {
    /// Fundamental frequency in Hz.
    pub freq_hz: f64,
    /// Start offset from the beginning of the chime in milliseconds.
    pub start_ms: u64,
    /// Ringing duration of this note in milliseconds.
    pub duration_ms: u64,
    /// Exponential decay time constant in milliseconds.
    pub decay_ms: f64,
    /// Relative note gain (`0.0..=1.0`).
    pub gain: f64,
}

const CHIME_SAMPLE_RATE: u32 = 48_000;

/// Synthesizes a rich, bright, click-free polyphonic bell/marimba PCM buffer (`48 kHz`, mono `S16LE`).
///
/// Each note layers fundamental + harmonic partials (2×, 3×, 4×, 5.04× shimmer) with faster
/// upper-partial decay, a 5 ms raised-cosine attack, natural exponential decay, and gentle
/// `tanh` soft-limiting so chimes sound crisp and clearly audible without ever clipping.
pub fn synthesize_chime_pcm(notes: &[ChimeNote], master_gain: f64) -> Vec<i16> {
    if notes.is_empty() {
        return Vec::new();
    }
    let total_ms = notes
        .iter()
        .map(|n| n.start_ms.saturating_add(n.duration_ms))
        .max()
        .unwrap_or(0)
        .saturating_add(25);
    let total_samples = ((total_ms as usize) * (CHIME_SAMPLE_RATE as usize)) / 1000;
    if total_samples == 0 {
        return Vec::new();
    }

    let mut mix = vec![0.0f64; total_samples];
    let sr = CHIME_SAMPLE_RATE as f64;
    let two_pi = std::f64::consts::TAU;

    for note in notes {
        let start_idx = ((note.start_ms as usize) * (CHIME_SAMPLE_RATE as usize)) / 1000;
        let len_samples = ((note.duration_ms as usize) * (CHIME_SAMPLE_RATE as usize)) / 1000;
        if len_samples == 0 || start_idx >= total_samples {
            continue;
        }
        let end_idx = (start_idx + len_samples).min(total_samples);
        let attack_s = 0.005;
        let release_s = 0.015;
        let dur_s = (end_idx - start_idx) as f64 / sr;
        let decay_s = (note.decay_ms / 1000.0).max(0.025);

        for (i, slot) in mix[start_idx..end_idx].iter_mut().enumerate() {
            let t = i as f64 / sr;
            let attack = if t < attack_s {
                0.5 * (1.0 - (std::f64::consts::PI * t / attack_s).cos())
            } else {
                1.0
            };
            let rem = dur_s - t;
            let release = if rem < release_s {
                0.5 * (1.0 - (std::f64::consts::PI * rem.max(0.0) / release_s).cos())
            } else {
                1.0
            };
            let env_base = (-t / decay_s).exp();
            let env_upper = (-t / (decay_s * 0.45)).exp();
            let env_shimmer = (-t / (decay_s * 0.22)).exp();

            let w = two_pi * note.freq_hz * t;
            let sample = (1.00 * w.sin() * env_base
                + 0.42 * (2.0 * w).sin() * env_upper
                + 0.20 * (3.0 * w).sin() * env_upper
                + 0.10 * (4.0 * w).sin() * env_shimmer
                + 0.06 * (5.04 * w).sin() * env_shimmer)
                * attack
                * release
                * note.gain;
            *slot += sample;
        }
    }

    let gain = master_gain.clamp(0.0, 1.0);
    mix.into_iter()
        .map(|s| {
            // Smooth saturation prevents hard clipping while keeping chimes punchy & full
            let shaped = (s * gain * 1.15).tanh() * 0.92;
            (shaped * f64::from(i16::MAX))
                .round()
                .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16
        })
        .collect()
}

static LAST_CHIME_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Atomically claims the 150 ms global notification chime slot so concurrent events cannot flood
/// audio sinks.
fn try_acquire_chime_slot() -> bool {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let mut prev = LAST_CHIME_MS.load(Ordering::Acquire);
    loop {
        if now_ms.saturating_sub(prev) < 150 {
            return false;
        }
        match LAST_CHIME_MS.compare_exchange_weak(prev, now_ms, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => return true,
            Err(cur) => prev = cur,
        }
    }
}

fn build_chime_sink(speaker_target: Option<&str>) -> Option<gst::Element> {
    #[cfg(test)]
    if speaker_target == Some("__conflux_test_fakesink__") {
        return gst::ElementFactory::make("fakesink")
            .property("sync", false)
            .build()
            .ok();
    }
    crate::platform::make_audio_sink(speaker_target, true).ok()
}

/// Synchronously plays synthesized `S16LE` 48 kHz mono PCM samples on `speaker_target`.
/// Returns `true` if GStreamer reached `Eos` without an error.
fn play_pcm_sync(speaker_target: Option<&str>, pcm: &[i16]) -> bool {
    if pcm.is_empty() {
        return false;
    }
    let pipeline = gst::Pipeline::new();
    let guard = crate::pipeline::PipelineStartGuard::new_null_on_drop(&pipeline);
    let Ok(src_elem) = gst::ElementFactory::make("appsrc").build() else {
        return false;
    };
    let Ok(appsrc) = src_elem.clone().downcast::<gstreamer_app::AppSrc>() else {
        return false;
    };
    let caps = gst::Caps::builder("audio/x-raw")
        .field("format", "S16LE")
        .field("layout", "interleaved")
        .field("rate", CHIME_SAMPLE_RATE as i32)
        .field("channels", 1i32)
        .build();
    appsrc.set_caps(Some(&caps));
    appsrc.set_format(gst::Format::Time);
    appsrc.set_is_live(false);

    let Ok(conv) = gst::ElementFactory::make("audioconvert").build() else {
        return false;
    };
    let Ok(resamp) = gst::ElementFactory::make("audioresample").build() else {
        return false;
    };
    let Some(sink) = build_chime_sink(speaker_target) else {
        return false;
    };
    if pipeline
        .add_many([&src_elem, &conv, &resamp, &sink])
        .is_err()
        || gst::Element::link_many([&src_elem, &conv, &resamp, &sink]).is_err()
    {
        return false;
    }

    let mut bytes = Vec::with_capacity(pcm.len() * 2);
    for s in pcm {
        bytes.extend_from_slice(&s.to_le_bytes());
    }
    let duration_ns =
        (pcm.len() as u64).saturating_mul(1_000_000_000) / u64::from(CHIME_SAMPLE_RATE);
    let mut buf = gst::Buffer::from_slice(bytes);
    if let Some(buf_mut) = buf.get_mut() {
        buf_mut.set_pts(gst::ClockTime::ZERO);
        buf_mut.set_duration(gst::ClockTime::from_nseconds(duration_ns));
    }

    let mut played = false;
    if pipeline.set_state(gst::State::Playing).is_ok() {
        let _ = appsrc.push_buffer(buf);
        let _ = appsrc.end_of_stream();
        if let Some(bus) = pipeline.bus() {
            let wait_ns = duration_ns.saturating_add(450_000_000);
            if let Some(msg) = bus.timed_pop_filtered(
                Some(gst::ClockTime::from_nseconds(wait_ns)),
                &[gst::MessageType::Eos, gst::MessageType::Error],
            ) {
                played = matches!(msg.view(), gst::MessageView::Eos(_));
            }
        } else {
            std::thread::sleep(std::time::Duration::from_nanos(duration_ns + 80_000_000));
            played = true;
        }
    }
    drop(guard);
    played
}

/// Plays a non-blocking polyphonic harmonic chime melody on the chosen speaker.
/// Rate-limited to at most one chime every 150 ms so rapid meeting events never flood audio sinks.
pub fn play_melody(speaker_target: Option<&str>, notes: &'static [ChimeNote], master_gain: f64) {
    if !try_acquire_chime_slot() {
        return;
    }
    let pcm = synthesize_chime_pcm(notes, master_gain);
    if pcm.is_empty() {
        return;
    }
    let target = speaker_target.map(ToOwned::to_owned);
    std::thread::spawn(move || {
        let _ = play_pcm_sync(target.as_deref(), &pcm);
    });
}

/// Plays a short non-blocking harmonic chime on the chosen speaker (backward-compatible helper).
pub fn play_chime(speaker_target: Option<&str>, freq_hz: f64, duration_ms: u64, volume: f64) {
    if !try_acquire_chime_slot() {
        return;
    }
    let notes = [ChimeNote {
        freq_hz,
        start_ms: 0,
        duration_ms: duration_ms.max(120),
        decay_ms: (duration_ms as f64 * 0.55).max(80.0),
        gain: 1.0,
    }];
    let pcm = synthesize_chime_pcm(&notes, (volume * 2.4).clamp(0.25, 0.72));
    if pcm.is_empty() {
        return;
    }
    let target = speaker_target.map(ToOwned::to_owned);
    std::thread::spawn(move || {
        let _ = play_pcm_sync(target.as_deref(), &pcm);
    });
}

/// Distinct pleasant harmonic audio cues for configurable meeting notifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotificationSound {
    Chat,
    ParticipantJoined,
    ParticipantLeft,
    HandRaised,
    LobbyAdmitted,
    ConnectionAlert,
}

const TEST_CHIME_NOTES: &[ChimeNote] = &[
    ChimeNote {
        freq_hz: 587.33,
        start_ms: 0,
        duration_ms: 280,
        decay_ms: 170.0,
        gain: 0.85,
    }, // D5
    ChimeNote {
        freq_hz: 739.99,
        start_ms: 85,
        duration_ms: 300,
        decay_ms: 185.0,
        gain: 0.90,
    }, // F#5
    ChimeNote {
        freq_hz: 880.00,
        start_ms: 170,
        duration_ms: 340,
        decay_ms: 210.0,
        gain: 0.95,
    }, // A5
    ChimeNote {
        freq_hz: 1174.66,
        start_ms: 255,
        duration_ms: 380,
        decay_ms: 240.0,
        gain: 1.0,
    }, // D6
];

const CHAT_NOTES: &[ChimeNote] = &[
    ChimeNote {
        freq_hz: 659.25,
        start_ms: 0,
        duration_ms: 170,
        decay_ms: 95.0,
        gain: 0.92,
    }, // E5
    ChimeNote {
        freq_hz: 987.77,
        start_ms: 75,
        duration_ms: 240,
        decay_ms: 145.0,
        gain: 1.0,
    }, // B5
];

const JOIN_NOTES: &[ChimeNote] = &[
    ChimeNote {
        freq_hz: 523.25,
        start_ms: 0,
        duration_ms: 220,
        decay_ms: 130.0,
        gain: 0.85,
    }, // C5
    ChimeNote {
        freq_hz: 659.25,
        start_ms: 80,
        duration_ms: 240,
        decay_ms: 145.0,
        gain: 0.92,
    }, // E5
    ChimeNote {
        freq_hz: 783.99,
        start_ms: 160,
        duration_ms: 300,
        decay_ms: 185.0,
        gain: 1.0,
    }, // G5
];

const LEAVE_NOTES: &[ChimeNote] = &[
    ChimeNote {
        freq_hz: 783.99,
        start_ms: 0,
        duration_ms: 190,
        decay_ms: 115.0,
        gain: 0.90,
    }, // G5
    ChimeNote {
        freq_hz: 587.33,
        start_ms: 95,
        duration_ms: 260,
        decay_ms: 160.0,
        gain: 0.92,
    }, // D5
];

const HAND_RAISED_NOTES: &[ChimeNote] = &[
    ChimeNote {
        freq_hz: 880.00,
        start_ms: 0,
        duration_ms: 210,
        decay_ms: 120.0,
        gain: 0.95,
    }, // A5
    ChimeNote {
        freq_hz: 1318.51,
        start_ms: 90,
        duration_ms: 310,
        decay_ms: 185.0,
        gain: 1.0,
    }, // E6
];

const LOBBY_ADMITTED_NOTES: &[ChimeNote] = &[
    ChimeNote {
        freq_hz: 739.99,
        start_ms: 0,
        duration_ms: 220,
        decay_ms: 135.0,
        gain: 0.88,
    }, // F#5
    ChimeNote {
        freq_hz: 932.33,
        start_ms: 90,
        duration_ms: 250,
        decay_ms: 155.0,
        gain: 0.94,
    }, // A#5
    ChimeNote {
        freq_hz: 1108.73,
        start_ms: 180,
        duration_ms: 340,
        decay_ms: 210.0,
        gain: 1.0,
    }, // C#6
];

const CONNECTION_ALERT_NOTES: &[ChimeNote] = &[
    ChimeNote {
        freq_hz: 587.33,
        start_ms: 0,
        duration_ms: 190,
        decay_ms: 110.0,
        gain: 0.95,
    }, // D5
    ChimeNote {
        freq_hz: 440.00,
        start_ms: 140,
        duration_ms: 280,
        decay_ms: 165.0,
        gain: 1.0,
    }, // A4
];

/// Returns the musical motif notes and master gain for a [`NotificationSound`].
pub fn notification_sound_notes(cue: NotificationSound) -> (&'static [ChimeNote], f64) {
    match cue {
        NotificationSound::Chat => (CHAT_NOTES, 0.56),
        NotificationSound::ParticipantJoined => (JOIN_NOTES, 0.52),
        NotificationSound::ParticipantLeft => (LEAVE_NOTES, 0.48),
        NotificationSound::HandRaised => (HAND_RAISED_NOTES, 0.58),
        NotificationSound::LobbyAdmitted => (LOBBY_ADMITTED_NOTES, 0.60),
        NotificationSound::ConnectionAlert => (CONNECTION_ALERT_NOTES, 0.62),
    }
}

fn parse_gtk_sound_theme_ini(contents: &str) -> Option<String> {
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=')
            && k.trim().eq_ignore_ascii_case("gtk-sound-theme-name")
        {
            let val = v.trim().trim_matches('"').trim();
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

fn parse_kde_sound_theme_ini(contents: &str) -> Option<String> {
    let mut in_sounds = false;
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_sounds = trimmed.eq_ignore_ascii_case("[Sounds]");
            continue;
        }
        if in_sounds
            && let Some((k, v)) = trimmed.split_once('=')
            && k.trim().eq_ignore_ascii_case("ThemeName")
        {
            let val = v.trim().trim_matches('"').trim();
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

fn read_user_desktop_sound_theme(
    config_home: Option<&Path>,
    home: Option<&Path>,
    xdg_current_desktop: Option<&str>,
) -> Option<String> {
    let cfg_dir = config_home
        .map(PathBuf::from)
        .or_else(|| home.map(|h| h.join(".config")))?;
    let is_kde = xdg_current_desktop
        .unwrap_or("")
        .split(':')
        .any(|t| t.eq_ignore_ascii_case("kde") || t.eq_ignore_ascii_case("plasma"));

    let read_kde = || {
        std::fs::read_to_string(cfg_dir.join("kdeglobals"))
            .ok()
            .and_then(|s| parse_kde_sound_theme_ini(&s))
    };
    let read_gtk = || {
        for sub in ["gtk-4.0/settings.ini", "gtk-3.0/settings.ini"] {
            if let Ok(s) = std::fs::read_to_string(cfg_dir.join(sub))
                && let Some(theme) = parse_gtk_sound_theme_ini(&s)
            {
                return Some(theme);
            }
        }
        None
    };

    if is_kde {
        read_kde().or_else(read_gtk)
    } else {
        read_gtk().or_else(read_kde)
    }
}

/// Computes the ordered XDG sound theme search list honoring explicit override, user desktop
/// config (`kdeglobals` / GTK `settings.ini`), active `XDG_CURRENT_DESKTOP`, and cross-DE
/// fallbacks.
pub(crate) fn sound_theme_search_order(
    env_override: Option<&str>,
    user_theme: Option<&str>,
    xdg_current_desktop: Option<&str>,
) -> Vec<String> {
    let mut themes: Vec<String> = Vec::with_capacity(8);
    let mut push_unique = |t: &str| {
        let clean = t.trim();
        if !clean.is_empty() && !themes.iter().any(|x| x == clean) {
            themes.push(clean.to_string());
        }
    };

    if let Some(env_t) = env_override {
        push_unique(env_t);
    }
    if let Some(user_t) = user_theme {
        push_unique(user_t);
    }

    if let Some(desktop) = xdg_current_desktop {
        let lower_tokens: Vec<String> = desktop
            .split(':')
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect();
        if lower_tokens.iter().any(|t| t == "kde" || t == "plasma") {
            push_unique("ocean");
            push_unique("oxygen");
        } else if lower_tokens.iter().any(|t| t == "ubuntu") {
            push_unique("Yaru");
            push_unique("gnome");
        } else if lower_tokens.iter().any(|t| t == "gnome") {
            push_unique("gnome");
            push_unique("Yaru");
        }
    }

    for fallback in ["freedesktop", "ocean", "oxygen", "Yaru", "gnome"] {
        push_unique(fallback);
    }
    themes
}

fn resolve_sound_theme_file_in(
    candidates: &[&str],
    base_dirs: &[PathBuf],
    themes: &[String],
) -> Option<PathBuf> {
    let exts = ["oga", "ogg", "wav"];
    for theme in themes {
        for dir in base_dirs {
            let stereo = dir.join(theme).join("stereo");
            if !stereo.is_dir() {
                continue;
            }
            for name in candidates {
                for ext in exts {
                    let path = stereo.join(format!("{name}.{ext}"));
                    if path.is_file() {
                        return Some(path);
                    }
                }
            }
        }
    }
    None
}

/// Resolves a native open-source Linux desktop sound-theme audio file (e.g. `ocean`, `Yaru`, or
/// `sound-theme-freedesktop` `.oga`/`.ogg`/`.wav`) matching the requested cue names.
fn resolve_sound_theme_file(candidates: &[&str]) -> Option<PathBuf> {
    if crate::platform::fake_media_enabled() {
        return None;
    }
    let mut base_dirs: Vec<PathBuf> = Vec::new();
    let home = std::env::var("HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
        && !xdg.trim().is_empty()
    {
        base_dirs.push(PathBuf::from(xdg).join("sounds"));
    } else if let Some(ref h) = home {
        base_dirs.push(h.join(".local/share/sounds"));
    }
    if let Ok(xdg_dirs) = std::env::var("XDG_DATA_DIRS") {
        for d in xdg_dirs.split(':').filter(|s| !s.trim().is_empty()) {
            base_dirs.push(PathBuf::from(d).join("sounds"));
        }
    }
    for fallback in ["/usr/local/share/sounds", "/usr/share/sounds"] {
        let p = PathBuf::from(fallback);
        if !base_dirs.contains(&p) {
            base_dirs.push(p);
        }
    }

    let env_theme = std::env::var("CONFLUX_SOUND_THEME").ok();
    let xdg_desktop = std::env::var("XDG_CURRENT_DESKTOP").ok();
    let cfg_home = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    let user_theme =
        read_user_desktop_sound_theme(cfg_home.as_deref(), home.as_deref(), xdg_desktop.as_deref());
    let themes = sound_theme_search_order(
        env_theme.as_deref(),
        user_theme.as_deref(),
        xdg_desktop.as_deref(),
    );
    resolve_sound_theme_file_in(candidates, &base_dirs, &themes)
}

/// Returns the freedesktop sound-theme event names for a [`NotificationSound`].
pub fn notification_sound_theme_names(cue: NotificationSound) -> &'static [&'static str] {
    match cue {
        NotificationSound::Chat => &["message-new-instant", "message", "dialog-information"],
        NotificationSound::ParticipantJoined => &["device-added", "service-login", "complete"],
        NotificationSound::ParticipantLeft => &["device-removed", "service-logout"],
        NotificationSound::HandRaised => &["bell", "dialog-question", "dialog-information"],
        NotificationSound::LobbyAdmitted => &["complete", "dialog-information"],
        NotificationSound::ConnectionAlert => &["dialog-warning", "dialog-error", "bell"],
    }
}

/// Synchronously attempts to decode and play a desktop sound-theme audio file on `speaker_target`.
/// Returns `true` ONLY if `decodebin` linked an audio pad and the pipeline reached `Eos` cleanly.
fn play_sound_file_sync(speaker_target: Option<&str>, path: &Path) -> bool {
    let pipeline = gst::Pipeline::new();
    let guard = crate::pipeline::PipelineStartGuard::new_null_on_drop(&pipeline);
    let Ok(src) = gst::ElementFactory::make("filesrc")
        .property("location", path.to_string_lossy().as_ref())
        .build()
    else {
        return false;
    };
    let Ok(decode) = gst::ElementFactory::make("decodebin").build() else {
        return false;
    };
    let Ok(conv) = gst::ElementFactory::make("audioconvert").build() else {
        return false;
    };
    let Ok(resamp) = gst::ElementFactory::make("audioresample").build() else {
        return false;
    };
    let Some(sink) = build_chime_sink(speaker_target) else {
        return false;
    };
    if pipeline
        .add_many([&src, &decode, &conv, &resamp, &sink])
        .is_err()
        || src.link(&decode).is_err()
        || gst::Element::link_many([&conv, &resamp, &sink]).is_err()
    {
        return false;
    }
    let pad_linked = Arc::new(AtomicBool::new(false));
    let pad_linked_cb = Arc::clone(&pad_linked);
    let conv_weak = conv.downgrade();
    decode.connect_pad_added(move |_, src_pad| {
        let Some(conv_el) = conv_weak.upgrade() else {
            return;
        };
        if let Some(sink_pad) = conv_el.static_pad("sink")
            && !sink_pad.is_linked()
            && src_pad.link(&sink_pad).is_ok()
        {
            pad_linked_cb.store(true, Ordering::Release);
        }
    });
    let mut succeeded = false;
    if pipeline.set_state(gst::State::Playing).is_ok()
        && let Some(bus) = pipeline.bus()
        && let Some(msg) = bus.timed_pop_filtered(
            Some(gst::ClockTime::from_seconds(4)),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        )
    {
        succeeded =
            matches!(msg.view(), gst::MessageView::Eos(_)) && pad_linked.load(Ordering::Acquire);
    }
    drop(guard);
    succeeded
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SoundPlaybackOutcome {
    ThemeFilePlayed,
    SynthesizedFallbackPlayed,
    Failed,
}

/// Attempts to play a resolved desktop sound-theme file; if decoding fails (e.g. missing
/// `ogg`/`vorbis` plugin or corrupt file), immediately falls back to synthesized PCM playback.
fn play_sound_file_or_fallback_sync(
    speaker_target: Option<&str>,
    path: &Path,
    fallback_notes: &[ChimeNote],
    fallback_gain: f64,
) -> SoundPlaybackOutcome {
    if play_sound_file_sync(speaker_target, path) {
        return SoundPlaybackOutcome::ThemeFilePlayed;
    }
    tracing::debug!(
        path = %path.display(),
        "desktop sound-theme decode failed; falling back to synthesized chime"
    );
    let pcm = synthesize_chime_pcm(fallback_notes, fallback_gain);
    if play_pcm_sync(speaker_target, &pcm) {
        SoundPlaybackOutcome::SynthesizedFallbackPlayed
    } else {
        SoundPlaybackOutcome::Failed
    }
}

fn spawn_sound_file_or_melody(
    speaker_target: Option<&str>,
    candidates: &[&str],
    fallback_notes: &'static [ChimeNote],
    fallback_gain: f64,
) {
    if !try_acquire_chime_slot() {
        return;
    }
    let resolved = resolve_sound_theme_file(candidates);
    let target = speaker_target.map(ToOwned::to_owned);
    std::thread::spawn(move || {
        if let Some(path) = resolved {
            let _ = play_sound_file_or_fallback_sync(
                target.as_deref(),
                &path,
                fallback_notes,
                fallback_gain,
            );
        } else {
            let pcm = synthesize_chime_pcm(fallback_notes, fallback_gain);
            let _ = play_pcm_sync(target.as_deref(), &pcm);
        }
    });
}

/// Plays a crisp open-source desktop speaker test sound (`complete.oga` / `audio-channel-front-center.oga`),
/// falling back to the synthesized arpeggio if no system sound theme is installed or decode fails.
pub fn play_test_chime(speaker_target: Option<&str>) {
    spawn_sound_file_or_melody(
        speaker_target,
        &["complete", "audio-channel-front-center", "bell"],
        TEST_CHIME_NOTES,
        0.62,
    );
}

/// Plays a crisp notification sound from the active open-source desktop sound theme
/// (`ocean` / `Yaru` / `sound-theme-freedesktop`), falling back to a synthesized chime if unavailable.
pub fn play_notification_chime(speaker_target: Option<&str>) {
    play_sound_cue(speaker_target, NotificationSound::Chat);
}

/// Plays a distinct open-source desktop notification sound for a specific meeting event on the
/// selected Conflux speaker, falling back to a synthesized chime if no theme is installed or decode fails.
pub fn play_sound_cue(speaker_target: Option<&str>, cue: NotificationSound) {
    let (notes, gain) = notification_sound_notes(cue);
    spawn_sound_file_or_melody(
        speaker_target,
        notification_sound_theme_names(cue),
        notes,
        gain,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthesize_notification_chimes_produce_rich_click_free_pcm() {
        let cues = [
            NotificationSound::Chat,
            NotificationSound::ParticipantJoined,
            NotificationSound::ParticipantLeft,
            NotificationSound::HandRaised,
            NotificationSound::LobbyAdmitted,
            NotificationSound::ConnectionAlert,
        ];
        for cue in cues {
            let (notes, gain) = notification_sound_notes(cue);
            let pcm = synthesize_chime_pcm(notes, gain);
            assert!(
                pcm.len() >= 10_000,
                "chime {cue:?} too short ({} samples)",
                pcm.len()
            );
            assert!(pcm[0].abs() < 64, "click at start of {cue:?}: {}", pcm[0]);
            assert!(
                pcm[pcm.len() - 1].abs() < 64,
                "click at end of {cue:?}: {}",
                pcm[pcm.len() - 1]
            );
            let peak = pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
            let rms = (pcm
                .iter()
                .map(|s| f64::from(*s) * f64::from(*s))
                .sum::<f64>()
                / pcm.len() as f64)
                .sqrt();
            assert!(
                peak > 10_000 && peak < 32_000,
                "unexpected peak for {cue:?}: {peak}"
            );
            assert!(
                rms > 2_000.0,
                "chime {cue:?} still too quiet (rms={rms:.1})"
            );
        }
        let test_pcm = synthesize_chime_pcm(TEST_CHIME_NOTES, 0.62);
        assert!(test_pcm.len() > 25_000);
    }

    #[test]
    fn notification_sound_theme_names_cover_all_cues() {
        for cue in [
            NotificationSound::Chat,
            NotificationSound::ParticipantJoined,
            NotificationSound::ParticipantLeft,
            NotificationSound::HandRaised,
            NotificationSound::LobbyAdmitted,
            NotificationSound::ConnectionAlert,
        ] {
            let names = notification_sound_theme_names(cue);
            assert!(!names.is_empty(), "empty sound theme names for {cue:?}");
            if let Some(path) = resolve_sound_theme_file(names) {
                assert!(
                    path.is_file(),
                    "resolved sound theme path must exist: {}",
                    path.display()
                );
            }
        }
    }

    #[test]
    fn sound_theme_search_order_respects_env_config_and_desktop() {
        // KDE prefers ocean/oxygen before freedesktop
        let kde = sound_theme_search_order(None, None, Some("KDE"));
        assert_eq!(kde[0], "ocean");
        assert_eq!(kde[1], "oxygen");
        assert_eq!(kde[2], "freedesktop");

        // Ubuntu prefers Yaru before freedesktop
        let ubuntu = sound_theme_search_order(None, None, Some("ubuntu:GNOME"));
        assert_eq!(ubuntu[0], "Yaru");
        assert_eq!(ubuntu[1], "gnome");
        assert_eq!(ubuntu[2], "freedesktop");

        // Plain GNOME prefers gnome before freedesktop
        let gnome = sound_theme_search_order(None, None, Some("GNOME"));
        assert_eq!(gnome[0], "gnome");
        assert_eq!(gnome[1], "Yaru");
        assert_eq!(gnome[2], "freedesktop");

        // Explicit CONFLUX_SOUND_THEME beats user config and DE defaults
        let overridden =
            sound_theme_search_order(Some("custom-chimes"), Some("oxygen"), Some("ubuntu:GNOME"));
        assert_eq!(overridden[0], "custom-chimes");
        assert_eq!(overridden[1], "oxygen");
        assert_eq!(overridden[2], "Yaru");

        // Minimal compositor (sway / unset) falls back cleanly to freedesktop first
        let sway = sound_theme_search_order(None, None, Some("sway"));
        assert_eq!(sway[0], "freedesktop");
    }

    #[test]
    fn parses_gtk_and_kde_user_sound_theme_configs() {
        let gtk_ini = "[Settings]\ngtk-theme-name=Adwaita\ngtk-sound-theme-name = Yaru\n";
        assert_eq!(parse_gtk_sound_theme_ini(gtk_ini).as_deref(), Some("Yaru"));

        let kde_ini = "[General]\nThemeName=breeze\n[Sounds]\nThemeName=ocean\n";
        assert_eq!(parse_kde_sound_theme_ini(kde_ini).as_deref(), Some("ocean"));
    }

    #[test]
    fn kde_desktop_prefers_ocean_sound_theme_over_freedesktop() {
        let tmp =
            std::env::temp_dir().join(format!("conflux-sound-theme-kde-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let fd_dir = tmp.join("sounds/freedesktop/stereo");
        let ocean_dir = tmp.join("sounds/ocean/stereo");
        std::fs::create_dir_all(&fd_dir).unwrap();
        std::fs::create_dir_all(&ocean_dir).unwrap();
        std::fs::write(fd_dir.join("message-new-instant.oga"), b"dummy").unwrap();
        std::fs::write(ocean_dir.join("message-new-instant.oga"), b"dummy").unwrap();

        let themes = sound_theme_search_order(None, None, Some("KDE"));
        let resolved =
            resolve_sound_theme_file_in(&["message-new-instant"], &[tmp.join("sounds")], &themes);
        let _ = std::fs::remove_dir_all(&tmp);
        assert_eq!(
            resolved.as_deref(),
            Some(ocean_dir.join("message-new-instant.oga").as_path()),
            "KDE session should prefer ocean sound theme over freedesktop when both exist"
        );
    }

    #[test]
    fn corrupt_sound_theme_file_falls_back_to_synthesized_chime() {
        crate::init().expect("GStreamer init");
        let tmp =
            std::env::temp_dir().join(format!("conflux-corrupt-chime-{}.oga", std::process::id()));
        std::fs::write(&tmp, b"NOT_A_VALID_OGG_OR_WAV_STREAM").unwrap();

        let (notes, gain) = notification_sound_notes(NotificationSound::Chat);
        let outcome =
            play_sound_file_or_fallback_sync(Some("__conflux_test_fakesink__"), &tmp, notes, gain);
        let _ = std::fs::remove_file(&tmp);

        assert_eq!(
            outcome,
            SoundPlaybackOutcome::SynthesizedFallbackPlayed,
            "corrupt/undecodable sound-theme file must transparently fall back to synthesized chime"
        );
    }
}
