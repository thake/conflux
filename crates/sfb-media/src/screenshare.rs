use crate::error::{MediaError, Result};
use ashpd::desktop::screencast::{CursorMode, Screencast, SourceType};
use ashpd::desktop::PersistMode;
use std::os::fd::{AsRawFd, OwnedFd};
use tracing::info;

/// Active Wayland ScreenCast session backed by `xdg-desktop-portal` + PipeWire.
#[derive(Debug)]
pub struct ScreenCastSession {
    pub pipewire_fd: OwnedFd,
    pub node_id: u32,
    pub width: u16,
    pub height: u16,
}

impl ScreenCastSession {
    pub fn raw_fd(&self) -> i32 {
        self.pipewire_fd.as_raw_fd()
    }
}

/// Computes an RDP-friendly target `(width, height)` from a portal-reported monitor/window
/// size, preserving aspect ratio, capping to `1920×1080`, and aligning to multiples of 4.
pub fn compute_share_dimensions(source: Option<(i32, i32)>) -> (u16, u16) {
    const MAX_W: f64 = 1920.0;
    const MAX_H: f64 = 1080.0;
    let Some((sw, sh)) = source else {
        return (1280, 720);
    };
    if sw <= 0 || sh <= 0 {
        return (1280, 720);
    }
    let scale = (MAX_W / sw as f64).min(MAX_H / sh as f64).min(1.0);
    let w = (((sw as f64 * scale).round() as u16) & !3).clamp(320, 1920);
    let h = (((sh as f64 * scale).round() as u16) & !3).clamp(240, 1080);
    (w, h)
}

/// Opens the native Wayland ScreenCast portal picker (Monitor or Window) and returns
/// the PipeWire FD + stream node ID for GStreamer `pipewiresrc`.
pub async fn request_wayland_screencast() -> Result<ScreenCastSession> {
    let proxy = Screencast::new()
        .await
        .map_err(|e| MediaError::ScreenCast(e.to_string()))?;

    let session = proxy
        .create_session()
        .await
        .map_err(|e| MediaError::ScreenCast(e.to_string()))?;

    proxy
        .select_sources(
            &session,
            CursorMode::Embedded,
            SourceType::Monitor | SourceType::Window,
            false,
            None,
            PersistMode::DoNot,
        )
        .await
        .map_err(|e| MediaError::ScreenCast(e.to_string()))?;

    let response = proxy
        .start(&session, None)
        .await
        .map_err(|e| MediaError::ScreenCast(e.to_string()))?
        .response()
        .map_err(|e| MediaError::ScreenCast(e.to_string()))?;

    let stream = response
        .streams()
        .first()
        .ok_or_else(|| MediaError::ScreenCast("no screen/window stream selected".into()))?;
    let node_id = stream.pipe_wire_node_id();
    let (width, height) = compute_share_dimensions(stream.size());

    let pipewire_fd = proxy
        .open_pipe_wire_remote(&session)
        .await
        .map_err(|e| MediaError::ScreenCast(e.to_string()))?;

    info!(node_id, width, height, portal_size = ?stream.size(), "Wayland ScreenCast PipeWire stream acquired");
    Ok(ScreenCastSession {
        pipewire_fd,
        node_id,
        width,
        height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_aspect_preserving_share_dimensions() {
        assert_eq!(compute_share_dimensions(None), (1280, 720));
        assert_eq!(compute_share_dimensions(Some((3840, 2160))), (1920, 1080));
        assert_eq!(compute_share_dimensions(Some((2560, 1600))), (1728, 1080));
        assert_eq!(compute_share_dimensions(Some((1280, 720))), (1280, 720));
        assert_eq!(compute_share_dimensions(Some((900, 1200))), (808, 1080));
    }
}
