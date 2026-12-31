//! Optional user-downloaded Robust Video Matting (RVM) MobileNetV3 model management.
//!
//! RVM is licensed under **GPL-3.0** and is **never** bundled in this repository or binary.
//! It is only downloaded on explicit user click into `$XDG_CACHE_HOME/conflux/models/`,
//! verified against its exact SHA-256 checksum, and can be deleted at any time from Settings.

use std::path::{Path, PathBuf};
use tracing::info;

use super::segmenter::invalidate_cached_rvm_model;

/// Official upstream release URL for optional user-downloaded Robust Video Matting (GPL-3.0).
pub const RVM_MODEL_URL: &str = "https://github.com/PeterL1n/RobustVideoMatting/releases/download/v1.0.0/rvm_mobilenetv3_fp32.onnx";
/// Expected SHA-256 digest of `rvm_mobilenetv3_fp32.onnx` v1.0.0.
pub const RVM_MODEL_SHA256: &str =
    "88d4531297118f595bf2fd60f6f566aec2e559393802d1f436c380f0cbbd2828";
/// Official GPL-3.0 license URL shown to the user before downloading RVM.
pub const RVM_MODEL_LICENSE_URL: &str =
    "https://github.com/PeterL1n/RobustVideoMatting/blob/master/LICENSE";
/// Expected approximate download size in bytes (~14.3 MiB).
pub const RVM_MODEL_EXPECTED_BYTES: u64 = 14_972_000;

/// Returns the user-local cache directory for optional downloaded ML models
/// (`$XDG_CACHE_HOME/conflux/models` or `$HOME/.cache/conflux/models`).
///
/// Honors the XDG Base Directory Specification by ignoring relative `XDG_CACHE_HOME` values
/// and never falling back to a shared world-writable `/tmp/conflux-models` path.
pub fn model_cache_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CACHE_HOME") {
        let trimmed = xdg.trim();
        let p = Path::new(trimmed);
        if !trimmed.is_empty() && p.is_absolute() {
            return p.join("conflux").join("models");
        }
    }
    if let Some(proj) = directories::ProjectDirs::from("org", "thake", "conflux") {
        return proj.cache_dir().join("models");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
        && Path::new(home.trim()).is_absolute()
    {
        return PathBuf::from(home.trim())
            .join(".cache")
            .join("conflux")
            .join("models");
    }
    PathBuf::new()
}

/// Returns the on-disk path where the optional user-downloaded RVM ONNX model is stored.
pub fn rvm_model_path() -> PathBuf {
    model_cache_dir().join("rvm_mobilenetv3_fp32.onnx")
}

/// Fast presence check for the optional user-downloaded RVM model file.
pub fn is_rvm_model_installed() -> bool {
    std::fs::metadata(rvm_model_path()).is_ok_and(|m| m.is_file() && m.len() > 10 * 1024 * 1024)
}

/// Computes the lowercase hex SHA-256 digest of a file on disk.
pub fn sha256_file_hex(path: &Path) -> Result<String, String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|e| format!("open failed: {e}"))?;
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("read failed: {e}"))?;
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
    }
    let digest = ctx.finish();
    Ok(digest.as_ref().iter().map(|b| format!("{b:02x}")).collect())
}

/// Downloads the optional GPL-3.0 Robust Video Matting MobileNetV3 ONNX model on explicit user
/// request, verifies its exact SHA-256 checksum, and atomically installs it into
/// [`rvm_model_path`]. Never called automatically.
///
/// All synchronous filesystem I/O and SHA-256 hashing run on a `spawn_blocking` thread so
/// Tokio worker threads are never blocked during the ~15 MiB model download.
pub async fn download_rvm_model<F>(on_progress: F) -> Result<PathBuf, String>
where
    F: Fn(u64, u64) + Send + 'static,
{
    use std::io::Write;
    let cache_dir = model_cache_dir();
    if cache_dir.as_os_str().is_empty() {
        return Err("no writable user cache directory ($XDG_CACHE_HOME or $HOME unset)".into());
    }
    let dest = cache_dir.join("rvm_mobilenetv3_fp32.onnx");
    let Some(parent) = dest.parent().map(Path::to_path_buf) else {
        return Err("invalid model cache path".into());
    };
    let tmp = parent.join(format!(
        ".rvm_mobilenetv3_fp32.onnx.{}.{}.part",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    let tmp_prep = tmp.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        std::fs::create_dir_all(&parent).map_err(|e| format!("failed to create cache dir: {e}"))?;
        let _ = std::fs::remove_file(&tmp_prep);
        Ok(())
    })
    .await
    .map_err(|e| format!("cache preparation task failed: {e}"))??;

    let client = reqwest::Client::builder()
        .user_agent(conflux_common::BROWSER_USER_AGENT)
        .connect_timeout(std::time::Duration::from_secs(15))
        .timeout(std::time::Duration::from_secs(180))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;
    let mut resp = client
        .get(RVM_MODEL_URL)
        .send()
        .await
        .map_err(|e| format!("download failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("download failed with HTTP {}", resp.status()));
    }
    let total = resp.content_length().unwrap_or(RVM_MODEL_EXPECTED_BYTES);

    let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::channel::<bytes::Bytes>(16);
    let tmp_writer = tmp.clone();
    let dest_writer = dest.clone();
    let writer_handle = tokio::task::spawn_blocking(move || -> Result<u64, String> {
        let mut file = std::fs::File::create(&tmp_writer)
            .map_err(|e| format!("failed to create temp file: {e}"))?;
        let mut hasher = ring::digest::Context::new(&ring::digest::SHA256);
        let mut written = 0u64;
        while let Some(chunk) = chunk_rx.blocking_recv() {
            if file.write_all(&chunk).is_err() {
                drop(file);
                let _ = std::fs::remove_file(&tmp_writer);
                return Err("disk write error while saving RVM model".into());
            }
            hasher.update(&chunk);
            written += chunk.len() as u64;
        }
        let _ = file.flush();
        drop(file);

        let digest = hasher.finish();
        let hex: String = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect();
        if hex != RVM_MODEL_SHA256 {
            let _ = std::fs::remove_file(&tmp_writer);
            return Err(format!(
                "SHA-256 verification failed for RVM model (expected {RVM_MODEL_SHA256}, got {hex})"
            ));
        }

        std::fs::rename(&tmp_writer, &dest_writer).map_err(|e| {
            let _ = std::fs::remove_file(&tmp_writer);
            format!("failed to finalize model file: {e}")
        })?;
        Ok(written)
    });

    let mut received = 0u64;
    let mut stream_err: Option<String> = None;
    while let Some(chunk_res) = resp.chunk().await.transpose() {
        match chunk_res {
            Ok(chunk) => {
                received += chunk.len() as u64;
                if chunk_tx.send(chunk).await.is_err() {
                    break;
                }
                on_progress(received, total);
            }
            Err(e) => {
                stream_err = Some(format!("download stream error: {e}"));
                break;
            }
        }
    }
    drop(chunk_tx);

    let write_res = writer_handle
        .await
        .map_err(|e| format!("RVM writer task panicked: {e}"))?;
    if let Some(err) = stream_err {
        let tmp_cleanup = tmp.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = std::fs::remove_file(&tmp_cleanup);
        })
        .await;
        return Err(err);
    }
    let written = write_res?;
    invalidate_cached_rvm_model();
    info!(path = %dest.display(), bytes = written, "Installed verified RVM MobileNetV3 model");
    Ok(dest)
}

/// Deletes the user-downloaded RVM model file from cache and releases its cached runtime plan.
pub fn delete_rvm_model() -> Result<(), String> {
    invalidate_cached_rvm_model();
    let path = rvm_model_path();
    if path.exists() {
        std::fs::remove_file(&path).map_err(|e| format!("failed to remove RVM model: {e}"))?;
    }
    Ok(())
}
