#[cfg(target_os = "linux")]
use crate::error::MediaError;
use crate::error::Result;
#[cfg(target_os = "linux")]
use ashpd::desktop::PersistMode;
#[cfg(target_os = "linux")]
use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};
#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd, OwnedFd};
#[cfg(target_os = "linux")]
use std::sync::Arc;
use tracing::{info, warn};

/// Active desktop screen-capture session.
///
/// On Linux this holds the `xdg-desktop-portal` + PipeWire `OwnedFd` and stream `node_id`.
/// On macOS (`avfvideosrc capture-screen=true`) and Windows (`d3d11screencapturesrc`)
/// GStreamer captures the primary screen directly without an external portal FD.
#[derive(Debug)]
pub struct ScreenCastSession {
    #[cfg(target_os = "linux")]
    pub pipewire_fd: Arc<OwnedFd>,
    /// Signals the background `xdg-desktop-portal` session owner task to call `session.close()`
    /// when this [`ScreenCastSession`] is dropped (works cleanly from any thread, including the
    /// GTK4 main thread).
    #[cfg(target_os = "linux")]
    portal_stop_tx: Option<tokio::sync::oneshot::Sender<()>>,
    /// Fires when the compositor / desktop portal externally closes the ScreenCast session
    /// (e.g., clicking "Stop" in GNOME Shell's top-bar orange sharing indicator), which often
    /// halts PipeWire buffers without emitting a GStreamer EOS.
    portal_closed_rx: Option<tokio::sync::oneshot::Receiver<()>>,
    pub node_id: u32,
    pub width: u16,
    pub height: u16,
    /// `true` when the user selected an entire physical monitor (`SourceType::Monitor`),
    /// `false` when sharing a single application window.
    pub is_monitor: bool,
    /// Logical monitor/window origin `(x, y)` reported by `xdg-desktop-portal` when available.
    pub position: Option<(i32, i32)>,
    /// Unscaled monitor/window logical size `(w, h)` reported by `xdg-desktop-portal` when available.
    pub portal_size: Option<(i32, i32)>,
}

#[cfg(target_os = "linux")]
impl Drop for ScreenCastSession {
    fn drop(&mut self) {
        if let Some(tx) = self.portal_stop_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl ScreenCastSession {
    /// Takes the one-shot notification channel that resolves if the compositor / desktop portal
    /// externally terminates the active ScreenCast session (e.g. GNOME top-bar Stop button).
    pub fn take_closed_receiver(&mut self) -> Option<tokio::sync::oneshot::Receiver<()>> {
        self.portal_closed_rx.take()
    }

    pub fn raw_fd(&self) -> i32 {
        #[cfg(target_os = "linux")]
        {
            self.pipewire_fd.as_raw_fd()
        }
        #[cfg(not(target_os = "linux"))]
        {
            -1
        }
    }

    /// Clones a ref-counted handle to the underlying PipeWire `OwnedFd` so downstream pipelines
    /// structurally outlive `ScreenCastSession` regardless of struct field drop order.
    #[cfg(target_os = "linux")]
    pub fn owned_fd(&self) -> Arc<OwnedFd> {
        Arc::clone(&self.pipewire_fd)
    }

    /// Creates a lightweight synthetic `ScreenCastSession` (backed by `/dev/null`, no portal call)
    /// for headless UI regression tests.
    pub fn synthetic_for_test(width: u16, height: u16) -> Option<Self> {
        Self::synthetic_with_meta_for_test(width, height, false, None)
    }

    /// Creates a synthetic monitor `ScreenCastSession` with explicit `is_monitor` & portal origin
    /// for headless multi-monitor / auto-hide Presenter Companion regression tests.
    pub fn synthetic_monitor_for_test(
        width: u16,
        height: u16,
        position: Option<(i32, i32)>,
    ) -> Option<Self> {
        Self::synthetic_with_meta_for_test(width, height, true, position)
    }

    fn synthetic_with_meta_for_test(
        width: u16,
        height: u16,
        is_monitor: bool,
        position: Option<(i32, i32)>,
    ) -> Option<Self> {
        #[cfg(target_os = "linux")]
        {
            let file = std::fs::File::open("/dev/null").ok()?;
            Some(Self {
                pipewire_fd: Arc::new(OwnedFd::from(file)),
                portal_stop_tx: None,
                portal_closed_rx: None,
                node_id: 0,
                width,
                height,
                is_monitor,
                position,
                portal_size: Some((i32::from(width), i32::from(height))),
            })
        }
        #[cfg(not(target_os = "linux"))]
        {
            Some(Self {
                portal_closed_rx: None,
                node_id: 0,
                width,
                height,
                is_monitor,
                position,
                portal_size: Some((i32::from(width), i32::from(height))),
            })
        }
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

/// Opens the native screen-capture session for the current OS:
/// - **Linux:** Wayland `xdg-desktop-portal` ScreenCast picker (Monitor or Window) -> PipeWire FD + node ID
/// - **macOS / Windows:** Returns a native 1280x720 desktop capture handle for `avfvideosrc` / `d3d11screencapturesrc`.
#[cfg(target_os = "linux")]
pub async fn request_wayland_screencast() -> Result<ScreenCastSession> {
    let proxy = Screencast::new()
        .await
        .map_err(|e| MediaError::ScreenCast(e.to_string()))?;

    let session = proxy
        .create_session(Default::default())
        .await
        .map_err(|e| MediaError::ScreenCast(e.to_string()))?;

    let acquire = async {
        proxy
            .select_sources(
                &session,
                SelectSourcesOptions::default()
                    .set_cursor_mode(CursorMode::EMBEDDED)
                    .set_sources(SourceType::MONITOR | SourceType::WINDOW)
                    .set_multiple(false)
                    .set_persist_mode(PersistMode::DoNot),
            )
            .await
            .map_err(|e| MediaError::ScreenCast(e.to_string()))?;

        let response = proxy
            .start(&session, None, Default::default())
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
        let portal_size = stream.size();
        let position = stream.position();
        let is_monitor = stream.source_type() == Some(SourceType::MONITOR);

        let pipewire_fd = proxy
            .open_pipe_wire_remote(&session, Default::default())
            .await
            .map_err(|e| MediaError::ScreenCast(e.to_string()))?;

        Ok::<_, MediaError>((
            pipewire_fd,
            node_id,
            width,
            height,
            is_monitor,
            position,
            portal_size,
        ))
    }
    .await;

    let (pipewire_fd, node_id, width, height, is_monitor, position, portal_size) = match acquire {
        Ok(vals) => vals,
        Err(err) => {
            // Explicitly close the portal session on any early error or user cancellation so
            // xdg-desktop-portal does not leak a dangling ScreenCast session.
            let _ = session.close().await;
            return Err(err);
        }
    };

    let (closed_tx, portal_closed_rx) = tokio::sync::oneshot::channel::<()>();
    let (portal_stop_tx, portal_stop_rx) = tokio::sync::oneshot::channel::<()>();
    let (sub_ready_tx, sub_ready_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        // Subscribe to `Session.Closed` BEFORE signaling `sub_ready_tx` so D-Bus `AddMatch`
        // registration is guaranteed complete before `request_wayland_screencast()` returns.
        let closed_stream = match session.receive_closed().await {
            Ok(s) => Some(s),
            Err(e) => {
                warn!(error = %e, "Failed to subscribe xdg-desktop-portal ScreenCast Session.Closed");
                None
            }
        };
        let _ = sub_ready_tx.send(());
        tokio::select! {
            biased;
            _ = portal_stop_rx => {
                let _ = session.close().await;
            }
            _ = async {
                if let Some(mut stream) = closed_stream {
                    use futures_util::StreamExt;
                    if stream.next().await.is_some() {
                        return;
                    }
                }
                std::future::pending::<()>().await;
            } => {
                info!("xdg-desktop-portal ScreenCast session closed externally by compositor");
                let _ = closed_tx.send(());
            }
        }
    });
    let _ = sub_ready_rx.await;

    info!(
        node_id,
        width,
        height,
        is_monitor,
        ?position,
        ?portal_size,
        "Wayland ScreenCast PipeWire stream acquired"
    );
    Ok(ScreenCastSession {
        pipewire_fd: Arc::new(pipewire_fd),
        portal_stop_tx: Some(portal_stop_tx),
        portal_closed_rx: Some(portal_closed_rx),
        node_id,
        width,
        height,
        is_monitor,
        position,
        portal_size,
    })
}

/// Non-Linux screen-capture session initializer (macOS AVFoundation / Windows D3D11).
#[cfg(not(target_os = "linux"))]
pub async fn request_wayland_screencast() -> Result<ScreenCastSession> {
    let (width, height) = compute_share_dimensions(None);
    info!(
        width,
        height, "Native desktop screen capture session initialized"
    );
    Ok(ScreenCastSession {
        portal_closed_rx: None,
        node_id: 0,
        width,
        height,
        is_monitor: true,
        position: None,
        portal_size: Some((i32::from(width), i32::from(height))),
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
