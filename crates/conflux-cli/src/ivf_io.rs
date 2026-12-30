//! Imperative I/O shell for VP8 IVF clip loading and procedural `ffmpeg` clip generation.
//!
//! Kept strictly separate from the pure IVF parser and ladder logic in [`crate::ivf`].
//! Async callers use [`generate_demo_clips_async`] so blocking `ffmpeg` subprocesses never stall
//! Tokio async worker threads.

use crate::ivf::{ClipLadder, IvfClip, IvfError, group_into_ladders, parse_ivf_bytes};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

/// Loads a VP8 IVF clip from disk.
pub fn load_ivf(path: &Path) -> Result<IvfClip, IvfError> {
    let data = std::fs::read(path).map_err(|source| IvfError::Io {
        path: path.display().to_string(),
        source,
    })?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("clip.ivf")
        .to_string();
    parse_ivf_bytes(name, &data)
}

/// Collects all `.ivf` clip paths from explicit `--clip` arguments and an optional `--clips-dir`.
pub fn collect_clip_paths(
    clips_dir: Option<&Path>,
    explicit_clips: &[PathBuf],
) -> Result<Vec<PathBuf>, IvfError> {
    let mut paths: Vec<PathBuf> = explicit_clips.to_vec();
    if let Some(dir) = clips_dir {
        let entries = std::fs::read_dir(dir).map_err(|source| IvfError::Io {
            path: dir.display().to_string(),
            source,
        })?;
        let mut dir_paths: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("ivf"))
            })
            .collect();
        dir_paths.sort();
        paths.extend(dir_paths);
    }
    Ok(paths)
}

/// Loads all configured VP8 IVF clips and groups multi-resolution variants into [`ClipLadder`]s.
pub fn load_clip_ladders(
    clips_dir: Option<&Path>,
    explicit_clips: &[PathBuf],
) -> Result<Vec<Arc<ClipLadder>>, IvfError> {
    let paths = collect_clip_paths(clips_dir, explicit_clips)?;
    if paths.is_empty() {
        return Err(IvfError::NoClipsFound);
    }
    let mut clips = Vec::with_capacity(paths.len());
    for p in paths {
        clips.push(Arc::new(load_ivf(&p)?));
    }
    group_into_ladders(clips)
}

/// Offloads [`load_clip_ladders`] onto Tokio's blocking pool so disk I/O never stalls async
/// worker threads.
pub async fn load_clip_ladders_async(
    clips_dir: Option<PathBuf>,
    explicit_clips: Vec<PathBuf>,
) -> Result<Vec<Arc<ClipLadder>>, IvfError> {
    tokio::task::spawn_blocking(move || load_clip_ladders(clips_dir.as_deref(), &explicit_clips))
        .await
        .map_err(|e| IvfError::Io {
            path: "clip-loader-task".into(),
            source: std::io::Error::other(e.to_string()),
        })?
}

fn target_vp8_bitrate_for_height(height: u32) -> &'static str {
    if height <= 200 {
        "220k"
    } else if height <= 400 {
        "650k"
    } else if height <= 720 {
        "1800k"
    } else {
        "3000k"
    }
}

/// Offloads [`generate_demo_clips`] onto Tokio's blocking pool so `ffmpeg` subprocesses never
/// block async runtime worker threads.
pub async fn generate_demo_clips_async(
    out_dir: PathBuf,
    count: usize,
    duration_secs: u32,
    resolutions: Vec<(u32, u32)>,
    fps: u32,
) -> Result<Vec<PathBuf>, IvfError> {
    tokio::task::spawn_blocking(move || {
        generate_demo_clips(&out_dir, count, duration_secs, &resolutions, fps)
    })
    .await
    .map_err(|e| IvfError::Ffmpeg(format!("clip generator task failed: {e}")))?
}

/// Generates `count` distinct procedural VP8 IVF clips across all `resolutions` via `ffmpeg`
/// (default 30 fps, keyframe every 1 s, multi-resolution naming `clip_{i}_{w}x{h}.ivf`).
pub fn generate_demo_clips(
    out_dir: &Path,
    count: usize,
    duration_secs: u32,
    resolutions: &[(u32, u32)],
    fps: u32,
) -> Result<Vec<PathBuf>, IvfError> {
    if count == 0 {
        return Err(IvfError::InvalidGenerationConfig("count must be >= 1"));
    }
    if resolutions.is_empty() {
        return Err(IvfError::InvalidGenerationConfig(
            "at least one resolution is required",
        ));
    }
    std::fs::create_dir_all(out_dir).map_err(|source| IvfError::Io {
        path: out_dir.display().to_string(),
        source,
    })?;
    let fps = fps.clamp(5, 60);
    let duration_str = duration_secs.max(1).to_string();
    let keyint = fps.to_string();

    let mut jobs: Vec<(usize, u32, u32, PathBuf)> = Vec::with_capacity(count * resolutions.len());
    for i in 0..count {
        for &(w, h) in resolutions {
            let out_path = out_dir.join(format!("clip_{}_{w}x{h}.ivf", i + 1));
            jobs.push((i, w, h, out_path));
        }
    }

    let cpus = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(2);
    let chunk_size = (cpus / 2).clamp(1, 8);
    let has_gradients = Command::new("ffmpeg")
        .args(["-hide_banner", "-filters"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains(" gradients "))
        .unwrap_or(false);

    let mut generated = Vec::with_capacity(jobs.len());
    for chunk in jobs.chunks(chunk_size) {
        let mut results: Vec<Result<PathBuf, IvfError>> = std::thread::scope(|s| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|(i, w, h, out_path)| {
                    let i = *i;
                    let w = *w;
                    let h = *h;
                    let out_path = out_path.clone();
                    let duration_str = duration_str.clone();
                    let keyint = keyint.clone();
                    s.spawn(move || {
                        let (input_spec, vf_opt) = match i % 5 {
                            0 => (format!("testsrc2=size={w}x{h}:rate={fps}"), None),
                            1 => (format!("mandelbrot=size={w}x{h}:rate={fps}"), None),
                            2 => (
                                format!(
                                    "life=size={w}x{h}:rate={fps}:mold=10:death_color=#0f172a:life_color=#38bdf8"
                                ),
                                None,
                            ),
                            3 => (
                                format!("smptehdbars=size={w}x{h}:rate={fps}"),
                                Some(format!("hue=H=2*PI*t/10+{i}")),
                            ),
                            _ if has_gradients => (
                                format!(
                                    "gradients=size={w}x{h}:rate={fps}:speed=0.04:c0=#1e1b4b:c1=#7c3aed:c2=#ec4899:c3=#f59e0b"
                                ),
                                None,
                            ),
                            _ => (format!("testsrc2=size={w}x{h}:rate={fps}"), None),
                        };

                        let mut cmd = Command::new("ffmpeg");
                        cmd.args([
                            "-y",
                            "-loglevel",
                            "error",
                            "-f",
                            "lavfi",
                            "-i",
                            &input_spec,
                            "-t",
                            &duration_str,
                        ]);
                        if let Some(vf) = vf_opt {
                            cmd.args(["-vf", &vf]);
                        }
                        cmd.args([
                            "-pix_fmt",
                            "yuv420p",
                            "-c:v",
                            "libvpx",
                            "-b:v",
                            target_vp8_bitrate_for_height(h),
                            "-g",
                            &keyint,
                            "-keyint_min",
                            &keyint,
                            "-deadline",
                            "realtime",
                            "-cpu-used",
                            "8",
                            "-threads",
                            "2",
                            "-f",
                            "ivf",
                        ])
                        .arg(&out_path);

                        let output = cmd.output().map_err(|e| {
                            IvfError::Ffmpeg(format!(
                                "failed to execute ffmpeg (is ffmpeg installed on PATH?): {e}"
                            ))
                        })?;
                        if !output.status.success() {
                            let stderr = String::from_utf8_lossy(&output.stderr);
                            return Err(IvfError::Ffmpeg(format!(
                                "generating {}: {}",
                                out_path.display(),
                                stderr.trim()
                            )));
                        }
                        Ok(out_path)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join()
                        .map_err(|_| IvfError::Ffmpeg("clip generator thread panicked".into()))?
                })
                .collect()
        });
        for res in results.drain(..) {
            generated.push(res?);
        }
    }
    Ok(generated)
}
