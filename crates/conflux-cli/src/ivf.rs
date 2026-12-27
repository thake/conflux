//! Pure functional VP8 IVF container parser and multi-resolution [`ClipLadder`] selector.
//!
//! Contains zero filesystem or process I/O (see [`crate::ivf_io`] for disk loading and `ffmpeg`
//! clip generation). All type invariants — non-empty frame vectors, at least one VP8 keyframe,
//! non-empty resolution ladders, and uniform rung FPS — are enforced at construction time.

use conflux_media::VideoQualityTier;
use std::collections::BTreeMap;
use std::sync::Arc;
use thiserror::Error;

/// Typed errors for IVF parsing, resolution parsing, and multi-resolution ladder assembly.
#[derive(Debug, Error)]
pub enum IvfError {
    #[error("invalid resolution `{spec}`: {reason}")]
    InvalidResolution { spec: String, reason: &'static str },
    #[error("{name}: invalid IVF header ({reason})")]
    InvalidHeader { name: String, reason: String },
    #[error("{name}: unsupported fourcc `{fourcc}` (expected VP80)")]
    UnsupportedCodec { name: String, fourcc: String },
    #[error("{name}: truncated or corrupt frame header/payload at byte offset {offset}")]
    TruncatedFrame { name: String, offset: usize },
    #[error("{name}: encountered 0-byte frame at byte offset {offset}")]
    EmptyFrame { name: String, offset: usize },
    #[error("{name}: no usable VP8 frames/keyframes (frames={frames}, keyframes={keyframes})")]
    NoUsableFrames {
        name: String,
        frames: usize,
        keyframes: usize,
    },
    #[error("ladder `{stem}` cannot be empty")]
    EmptyLadder { stem: String },
    #[error(
        "ladder `{stem}` has mixed rung frame rates ({expected_fps} fps vs {found_fps} fps in `{clip}`)"
    )]
    MismatchedRungFps {
        stem: String,
        expected_fps: u32,
        found_fps: u32,
        clip: String,
    },
    #[error("I/O error for {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("no .ivf clips found (pass --clips-dir / --clip or --auto-generate-clips)")]
    NoClipsFound,
    #[error("invalid clip generation config: {0}")]
    InvalidGenerationConfig(&'static str),
    #[error("ffmpeg execution failed: {0}")]
    Ffmpeg(String),
}

/// Parsed VP8 IVF clip held in immutable `Arc<[u8]>` frames for zero-copy, zero-encode streaming.
///
/// Construction via [`parse_ivf_bytes`] guarantees `!frames.is_empty()` and
/// `!keyframe_indices.is_empty()`.
#[derive(Debug, Clone)]
pub struct IvfClip {
    name: String,
    width: u32,
    height: u32,
    fps: u32,
    frames: Vec<Arc<[u8]>>,
    keyframe_indices: Vec<usize>,
}

impl IvfClip {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    #[cfg(test)]
    pub fn fps(&self) -> u32 {
        self.fps
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    /// Returns a zero-copy `Arc<[u8]>` handle to the frame at `index % self.frame_count()`.
    pub fn frame_arc(&self, index: usize) -> Arc<[u8]> {
        Arc::clone(&self.frames[index % self.frames.len()])
    }

    #[cfg(test)]
    pub fn keyframe_indices(&self) -> &[usize] {
        &self.keyframe_indices
    }

    /// Returns the first keyframe index at or after `current`, wrapping to the first keyframe.
    pub fn next_keyframe_index(&self, current: usize) -> usize {
        self.keyframe_indices
            .iter()
            .copied()
            .find(|&k| k >= current)
            .unwrap_or(self.keyframe_indices[0])
    }

    /// Picks a deterministic staggered starting keyframe for `bot_idx` so multiple bots sharing
    /// the same clip play visibly out of phase.
    pub fn staggered_start_index(&self, bot_idx: usize) -> usize {
        let kf_count = self.keyframe_indices.len();
        self.keyframe_indices[(bot_idx * 5) % kf_count]
    }
}

/// One visual clip available at one or more resolutions, sorted ascending by pixel area
/// (e.g. `320x180`, `640x360`, `1280x720` @ 30 fps).
///
/// Construction via [`ClipLadder::try_new`] guarantees `!rungs.is_empty()` and uniform FPS across
/// all rungs.
#[derive(Debug, Clone)]
pub struct ClipLadder {
    stem: String,
    rungs: Vec<Arc<IvfClip>>,
}

impl ClipLadder {
    /// Builds a validated [`ClipLadder`], sorting rungs ascending by pixel area and ensuring
    /// non-emptiness and uniform FPS across rungs.
    pub fn try_new(
        stem: impl Into<String>,
        mut rungs: Vec<Arc<IvfClip>>,
    ) -> Result<Self, IvfError> {
        let stem = stem.into();
        if rungs.is_empty() {
            return Err(IvfError::EmptyLadder { stem });
        }
        rungs.sort_by_key(|c| (u64::from(c.width) * u64::from(c.height), c.width, c.height));
        let expected_fps = rungs[0].fps;
        for rung in &rungs[1..] {
            if rung.fps != expected_fps {
                return Err(IvfError::MismatchedRungFps {
                    stem,
                    expected_fps,
                    found_fps: rung.fps,
                    clip: rung.name.clone(),
                });
            }
        }
        Ok(Self { stem, rungs })
    }

    pub fn stem(&self) -> &str {
        &self.stem
    }

    pub fn rung_count(&self) -> usize {
        self.rungs.len()
    }

    pub fn fps(&self) -> u32 {
        self.rungs[0].fps
    }

    pub fn lowest(&self) -> &Arc<IvfClip> {
        &self.rungs[0]
    }

    pub fn highest(&self) -> &Arc<IvfClip> {
        &self.rungs[self.rungs.len() - 1]
    }

    pub fn middle(&self) -> &Arc<IvfClip> {
        &self.rungs[self.rungs.len() / 2]
    }

    /// Selects the rung matching a WebRTC simulcast RID (`"q"` low, `"h"` mid, `"f"` high).
    pub fn rung_for_rid(&self, rid: &str) -> &Arc<IvfClip> {
        match rid {
            "q" => self.lowest(),
            "h" => self.middle(),
            "f" => self.highest(),
            _ => self.highest(),
        }
    }

    /// Selects the best single-stream rung given an optional height ceiling (`0` = uncapped) and
    /// adaptive quality tier (`Low` / `Medium` / `High`).
    pub fn rung_for_constraints(&self, max_height: u32, tier: VideoQualityTier) -> &Arc<IvfClip> {
        if max_height > 0 {
            return self
                .rungs
                .iter()
                .rev()
                .find(|c| c.height <= max_height)
                .unwrap_or_else(|| self.lowest());
        }
        match tier {
            VideoQualityTier::Low => self.lowest(),
            VideoQualityTier::Medium => self.middle(),
            VideoQualityTier::High => self.highest(),
        }
    }

    /// Human-readable summary of available resolutions (e.g. `"320x180/640x360/1280x720 @ 30 fps"`).
    pub fn summary(&self) -> String {
        let dims: Vec<String> = self
            .rungs
            .iter()
            .map(|r| format!("{}x{}", r.width, r.height))
            .collect();
        format!("{} @ {} fps", dims.join("/"), self.fps())
    }
}

/// Parses a `WIDTHxHEIGHT` string (e.g. `"1280x720"`).
pub fn parse_resolution(spec: &str) -> Result<(u32, u32), IvfError> {
    let trimmed = spec.trim();
    let Some((w_str, h_str)) = trimmed.split_once(['x', 'X']) else {
        return Err(IvfError::InvalidResolution {
            spec: spec.to_string(),
            reason: "expected WIDTHxHEIGHT",
        });
    };
    let w: u32 = w_str.parse().map_err(|_| IvfError::InvalidResolution {
        spec: spec.to_string(),
        reason: "invalid width",
    })?;
    let h: u32 = h_str.parse().map_err(|_| IvfError::InvalidResolution {
        spec: spec.to_string(),
        reason: "invalid height",
    })?;
    if !(64..=3840).contains(&w) || !(64..=2160).contains(&h) {
        return Err(IvfError::InvalidResolution {
            spec: spec.to_string(),
            reason: "out of supported range (64x64..3840x2160)",
        });
    }
    Ok((w, h))
}

/// Extracts a resolution-independent stem from a clip filename so multi-resolution renders
/// (`clip_1_320x180.ivf`, `clip_1_640x360.ivf`, `clip_1_1280x720.ivf`) group into one [`ClipLadder`].
pub fn clip_stem(filename: &str) -> String {
    let no_ext = filename
        .strip_suffix(".ivf")
        .or_else(|| filename.strip_suffix(".IVF"))
        .unwrap_or(filename);
    if let Some((prefix, suffix)) = no_ext.rsplit_once('_')
        && !prefix.is_empty()
        && parse_resolution(suffix).is_ok()
    {
        return prefix.to_string();
    }
    no_ext.to_string()
}

fn read_u16_le(data: &[u8], offset: usize) -> Option<u16> {
    let slice = data.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(data: &[u8], offset: usize) -> Option<u32> {
    let slice = data.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// Parses raw bytes of an IVF container carrying VP8 (`VP80`) bitstreams.
pub fn parse_ivf_bytes(name: impl Into<String>, data: &[u8]) -> Result<IvfClip, IvfError> {
    let name = name.into();
    if data.len() < 32 || data.get(0..4) != Some(b"DKIF".as_slice()) {
        return Err(IvfError::InvalidHeader {
            name,
            reason: "missing DKIF magic or shorter than 32 bytes".into(),
        });
    }
    let header_len = read_u16_le(data, 6).unwrap_or(0) as usize;
    if header_len < 32 || header_len > data.len() {
        return Err(IvfError::InvalidHeader {
            name,
            reason: format!("invalid header length {header_len}"),
        });
    }
    let fourcc = &data[8..12];
    if fourcc != b"VP80" {
        return Err(IvfError::UnsupportedCodec {
            name,
            fourcc: String::from_utf8_lossy(fourcc).into_owned(),
        });
    }
    let width = u32::from(read_u16_le(data, 12).unwrap_or(0)).max(16);
    let height = u32::from(read_u16_le(data, 14).unwrap_or(0)).max(16);
    let timebase_den = read_u32_le(data, 16).unwrap_or(0);
    let timebase_num = read_u32_le(data, 20).unwrap_or(1).max(1);
    let fps = (timebase_den / timebase_num).clamp(5, 60);

    let mut frames: Vec<Arc<[u8]>> = Vec::new();
    let mut keyframe_indices = Vec::new();
    let mut pos = header_len;
    while pos < data.len() {
        let Some(frame_start) = pos.checked_add(12) else {
            return Err(IvfError::TruncatedFrame { name, offset: pos });
        };
        if frame_start > data.len() {
            return Err(IvfError::TruncatedFrame { name, offset: pos });
        }
        let size = read_u32_le(data, pos).unwrap_or(0) as usize;
        if size == 0 {
            return Err(IvfError::EmptyFrame { name, offset: pos });
        }
        let Some(frame_end) = frame_start.checked_add(size) else {
            return Err(IvfError::TruncatedFrame { name, offset: pos });
        };
        if frame_end > data.len() {
            return Err(IvfError::TruncatedFrame { name, offset: pos });
        }
        let frame_slice = &data[frame_start..frame_end];
        // RFC 6386 §9.1: VP8 frame tag bit 0 is `0` for keyframes, `1` for interframes.
        if (frame_slice[0] & 0x01) == 0 {
            keyframe_indices.push(frames.len());
        }
        frames.push(Arc::<[u8]>::from(frame_slice));
        pos = frame_end;
    }
    if frames.is_empty() || keyframe_indices.is_empty() {
        return Err(IvfError::NoUsableFrames {
            name,
            frames: frames.len(),
            keyframes: keyframe_indices.len(),
        });
    }
    Ok(IvfClip {
        name,
        width,
        height,
        fps,
        frames,
        keyframe_indices,
    })
}

/// Groups parsed IVF clips by resolution-independent stem into ascending [`ClipLadder`]s.
pub fn group_into_ladders(clips: Vec<Arc<IvfClip>>) -> Result<Vec<Arc<ClipLadder>>, IvfError> {
    let mut grouped: BTreeMap<String, Vec<Arc<IvfClip>>> = BTreeMap::new();
    for clip in clips {
        let stem = clip_stem(clip.name());
        grouped.entry(stem).or_default().push(clip);
    }
    grouped
        .into_iter()
        .map(|(stem, rungs)| ClipLadder::try_new(stem, rungs).map(Arc::new))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn build_synthetic_ivf(
        fourcc: &[u8; 4],
        width: u16,
        height: u16,
        fps: u32,
        frames: &[&[u8]],
    ) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"DKIF");
        buf.extend_from_slice(&0u16.to_le_bytes()); // version
        buf.extend_from_slice(&32u16.to_le_bytes()); // header len
        buf.extend_from_slice(fourcc);
        buf.extend_from_slice(&width.to_le_bytes());
        buf.extend_from_slice(&height.to_le_bytes());
        buf.extend_from_slice(&fps.to_le_bytes()); // timebase_den
        buf.extend_from_slice(&1u32.to_le_bytes()); // timebase_num
        buf.extend_from_slice(&(frames.len() as u32).to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes()); // unused
        for (i, frame) in frames.iter().enumerate() {
            buf.extend_from_slice(&(frame.len() as u32).to_le_bytes());
            buf.extend_from_slice(&(i as u64).to_le_bytes());
            buf.extend_from_slice(frame);
        }
        buf
    }

    #[test]
    fn parses_vp8_ivf_dimensions_30fps_and_keyframes() {
        let kf0: &[u8] = &[0x10, 0x00, 0x00, 0x9d, 0x01, 0x2a];
        let p1: &[u8] = &[0x11, 0x22, 0x33];
        let p2: &[u8] = &[0x11, 0x44, 0x55];
        let kf3: &[u8] = &[0x30, 0x00, 0x00, 0x9d, 0x01, 0x2a];
        let p4: &[u8] = &[0x11, 0x66, 0x77];
        let raw = build_synthetic_ivf(b"VP80", 1280, 720, 30, &[kf0, p1, p2, kf3, p4]);

        let clip = parse_ivf_bytes("clip_1_1280x720.ivf", &raw).expect("valid IVF must parse");
        assert_eq!(clip.width(), 1280);
        assert_eq!(clip.height(), 720);
        assert_eq!(clip.fps(), 30);
        assert_eq!(clip.frame_count(), 5);
        assert_eq!(clip.keyframe_indices(), &[0, 3]);
        assert_eq!(clip.next_keyframe_index(0), 0);
        assert_eq!(clip.next_keyframe_index(1), 3);
        assert_eq!(clip.next_keyframe_index(3), 3);
        assert_eq!(clip.next_keyframe_index(4), 0);
    }

    #[test]
    fn rejects_corrupt_truncated_zero_length_overflow_and_mixed_fps_ladders() {
        let kf: &[u8] = &[0x10, 0x00, 0x00];
        let mut truncated = build_synthetic_ivf(b"VP80", 320, 180, 30, &[kf]);
        truncated.pop();
        assert!(matches!(
            parse_ivf_bytes("trunc.ivf", &truncated),
            Err(IvfError::TruncatedFrame { .. })
        ));

        let mut overflow = build_synthetic_ivf(b"VP80", 320, 180, 30, &[kf]);
        // Overwrite frame size to u32::MAX to test checked_add safety.
        overflow[32..36].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(matches!(
            parse_ivf_bytes("overflow.ivf", &overflow),
            Err(IvfError::TruncatedFrame { .. })
        ));

        let zero_frame = build_synthetic_ivf(b"VP80", 320, 180, 30, &[&[]]);
        assert!(matches!(
            parse_ivf_bytes("empty.ivf", &zero_frame),
            Err(IvfError::EmptyFrame { .. })
        ));

        let mut bad_hdr_len = build_synthetic_ivf(b"VP80", 320, 180, 30, &[kf]);
        bad_hdr_len[6..8].copy_from_slice(&16u16.to_le_bytes());
        assert!(matches!(
            parse_ivf_bytes("badhdr.ivf", &bad_hdr_len),
            Err(IvfError::InvalidHeader { .. })
        ));

        let c30 = Arc::new(
            parse_ivf_bytes(
                "clip_1_320x180.ivf",
                &build_synthetic_ivf(b"VP80", 320, 180, 30, &[kf]),
            )
            .unwrap(),
        );
        let c15 = Arc::new(
            parse_ivf_bytes(
                "clip_1_640x360.ivf",
                &build_synthetic_ivf(b"VP80", 640, 360, 15, &[kf]),
            )
            .unwrap(),
        );
        assert!(matches!(
            group_into_ladders(vec![c30, c15]),
            Err(IvfError::MismatchedRungFps { .. })
        ));
    }

    #[test]
    fn groups_multi_resolution_clips_into_sorted_ladders_and_selects_rungs() {
        assert_eq!(clip_stem("clip_1_1280x720.ivf"), "clip_1");
        assert_eq!(clip_stem("clip_1_320x180.ivf"), "clip_1");
        assert_eq!(clip_stem("clip_1.ivf"), "clip_1");
        assert_eq!(parse_resolution("640x360").unwrap(), (640, 360));
        assert!(parse_resolution("invalid").is_err());

        let kf: &[u8] = &[0x10, 0x00, 0x00];
        let c720 = Arc::new(
            parse_ivf_bytes(
                "clip_1_1280x720.ivf",
                &build_synthetic_ivf(b"VP80", 1280, 720, 30, &[kf]),
            )
            .unwrap(),
        );
        let c180 = Arc::new(
            parse_ivf_bytes(
                "clip_1_320x180.ivf",
                &build_synthetic_ivf(b"VP80", 320, 180, 30, &[kf]),
            )
            .unwrap(),
        );
        let c360 = Arc::new(
            parse_ivf_bytes(
                "clip_1_640x360.ivf",
                &build_synthetic_ivf(b"VP80", 640, 360, 30, &[kf]),
            )
            .unwrap(),
        );
        let ladders = group_into_ladders(vec![c720, c180, c360]).unwrap();
        assert_eq!(ladders.len(), 1);
        let l = &ladders[0];
        assert_eq!(l.rung_for_rid("q").height(), 180);
        assert_eq!(l.rung_for_rid("h").height(), 360);
        assert_eq!(l.rung_for_rid("f").height(), 720);
        assert_eq!(
            l.rung_for_constraints(240, VideoQualityTier::High).height(),
            180
        );
        assert_eq!(
            l.rung_for_constraints(480, VideoQualityTier::High).height(),
            360
        );
        assert_eq!(
            l.rung_for_constraints(0, VideoQualityTier::High).height(),
            720
        );
    }
}
