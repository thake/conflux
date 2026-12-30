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
use tracing::info;
#[cfg(target_os = "linux")]
use tracing::warn;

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
    /// `true` when capturing via Linux X11 `ximagesrc` fallback instead of Wayland PipeWire portal.
    pub is_x11: bool,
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

    /// Returns inclusive X11 pixel crop bounds `(startx, starty, endx, endy)` for `ximagesrc`
    /// when `is_x11` is set and a physical monitor rectangle was captured.
    pub fn x11_crop_bounds(&self) -> Option<(u32, u32, u32, u32)> {
        if !self.is_x11 {
            return None;
        }
        let (x, y) = self.position?;
        let (w, h) = self.portal_size?;
        if w <= 0 || h <= 0 {
            return None;
        }
        let sx = x.max(0) as u32;
        let sy = y.max(0) as u32;
        let ex = sx.saturating_add((w as u32).saturating_sub(1));
        let ey = sy.saturating_add((h as u32).saturating_sub(1));
        Some((sx, sy, ex, ey))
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
                is_x11: false,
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
                is_x11: false,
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
    request_wayland_screencast_with_parent(None).await
}

/// Opens a Linux ScreenCast session via `xdg-desktop-portal` (attaching to `parent_window_id`
/// when supplied, e.g. `"wayland:<handle>"` or `"x11:<xid>"` for modal focus on KDE/wlroots),
/// dynamically intersecting portal-advertised `available_source_types()` and
/// `available_cursor_modes()`, and falling back to X11 `ximagesrc` on X11 sessions where
/// `org.freedesktop.portal.ScreenCast` is unavailable.
#[cfg(target_os = "linux")]
pub async fn request_wayland_screencast_with_parent(
    parent_window_id: Option<String>,
) -> Result<ScreenCastSession> {
    request_wayland_screencast_with_parent_and_x11_rect(parent_window_id, None).await
}

/// Same as [`request_wayland_screencast_with_parent`], additionally supplying the physical
/// `(x, y, width, height)` rectangle of the active monitor so the X11 `ximagesrc` fallback crops
/// cleanly to one monitor at native resolution instead of capturing the entire multi-monitor root.
#[cfg(target_os = "linux")]
pub async fn request_wayland_screencast_with_parent_and_x11_rect(
    parent_window_id: Option<String>,
    x11_monitor_rect: Option<(i32, i32, i32, i32)>,
) -> Result<ScreenCastSession> {
    let proxy = match Screencast::new().await {
        Ok(p) => p,
        Err(portal_err) => {
            if let Some(x11_sess) =
                try_x11_screencast_fallback(&portal_err.to_string(), x11_monitor_rect)
            {
                return Ok(x11_sess);
            }
            return Err(MediaError::ScreenCast(portal_err.to_string()));
        }
    };

    let session = match proxy.create_session(Default::default()).await {
        Ok(s) => s,
        Err(portal_err) => {
            if let Some(x11_sess) =
                try_x11_screencast_fallback(&portal_err.to_string(), x11_monitor_rect)
            {
                return Ok(x11_sess);
            }
            return Err(MediaError::ScreenCast(portal_err.to_string()));
        }
    };

    let desired_sources = SourceType::MONITOR | SourceType::WINDOW;
    let sources = match proxy.available_source_types().await {
        Ok(avail) if !(avail & desired_sources).is_empty() => avail & desired_sources,
        Ok(avail) if !avail.is_empty() => avail,
        _ => SourceType::MONITOR,
    };
    let cursor_mode = match proxy.available_cursor_modes().await {
        Ok(avail) if avail.contains(CursorMode::EMBEDDED) => CursorMode::EMBEDDED,
        Ok(avail) if avail.contains(CursorMode::METADATA) => CursorMode::METADATA,
        Ok(avail) if avail.contains(CursorMode::HIDDEN) => CursorMode::HIDDEN,
        _ => CursorMode::EMBEDDED,
    };
    let parent_ident: Option<ashpd::WindowIdentifier> = parent_window_id.as_deref().and_then(|s| {
        if let Some(hex) = s.strip_prefix("x11:") {
            let xid = std::os::raw::c_ulong::from_str_radix(hex.trim_start_matches("0x"), 16)
                .ok()
                .or_else(|| hex.parse::<std::os::raw::c_ulong>().ok())?;
            Some(ashpd::WindowIdentifier::from_xid(xid))
        } else if let Some(handle) = s.strip_prefix("wayland:") {
            (!handle.is_empty())
                .then(|| ashpd::WindowIdentifier::from_xdg_foreign_exported(handle.to_string()))
        } else {
            None
        }
    });

    let acquire = async {
        proxy
            .select_sources(
                &session,
                SelectSourcesOptions::default()
                    .set_cursor_mode(cursor_mode)
                    .set_sources(sources)
                    .set_multiple(false)
                    .set_persist_mode(PersistMode::DoNot),
            )
            .await
            .map_err(|e| (false, MediaError::ScreenCast(e.to_string())))?;

        let response = proxy
            .start(&session, parent_ident.as_ref(), Default::default())
            .await
            .map_err(|e| (false, MediaError::ScreenCast(e.to_string())))?
            .response()
            .map_err(|e| {
                let cancelled = matches!(
                    e,
                    ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled)
                );
                (cancelled, MediaError::ScreenCast(e.to_string()))
            })?;

        let stream = response.streams().first().ok_or_else(|| {
            (
                false,
                MediaError::ScreenCast("no screen/window stream selected".into()),
            )
        })?;
        let node_id = stream.pipe_wire_node_id();
        let (width, height) = compute_share_dimensions(stream.size());
        let portal_size = stream.size();
        let position = stream.position();
        let is_monitor = stream.source_type() == Some(SourceType::MONITOR);

        let pipewire_fd = proxy
            .open_pipe_wire_remote(&session, Default::default())
            .await
            .map_err(|e| (false, MediaError::ScreenCast(e.to_string())))?;

        Ok::<_, (bool, MediaError)>((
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
        Err((user_cancelled, err)) => {
            // Explicitly close the portal session on any early error or user cancellation so
            // xdg-desktop-portal does not leak a dangling ScreenCast session.
            let _ = session.close().await;
            if !user_cancelled
                && let Some(x11_sess) =
                    try_x11_screencast_fallback(&err.to_string(), x11_monitor_rect)
            {
                return Ok(x11_sess);
            }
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
        is_x11: false,
    })
}

/// Fallback screen capture for X11 desktops/WMs (XFCE, MATE, Cinnamon, i3, LXQt) that do not run
/// `xdg-desktop-portal` + PipeWire ScreenCast.
#[cfg(target_os = "linux")]
fn try_x11_screencast_fallback(
    portal_err: &str,
    x11_monitor_rect: Option<(i32, i32, i32, i32)>,
) -> Option<ScreenCastSession> {
    let is_x11 = std::env::var("XDG_SESSION_TYPE")
        .ok()
        .is_some_and(|s| s.eq_ignore_ascii_case("x11"))
        || (std::env::var("WAYLAND_DISPLAY").is_err() && std::env::var("DISPLAY").is_ok());
    if !is_x11 || gstreamer::ElementFactory::find("ximagesrc").is_none() {
        return None;
    }
    let file = std::fs::File::open("/dev/null").ok()?;
    let (position, portal_size) = match x11_monitor_rect {
        Some((x, y, w, h)) if w > 0 && h > 0 => (Some((x, y)), Some((w, h))),
        _ => (None, None),
    };
    let (width, height) = compute_share_dimensions(portal_size);
    warn!(
        portal_err,
        ?position,
        ?portal_size,
        width,
        height,
        "xdg-desktop-portal ScreenCast unavailable on X11; falling back to GStreamer ximagesrc"
    );
    Some(ScreenCastSession {
        pipewire_fd: Arc::new(OwnedFd::from(file)),
        portal_stop_tx: None,
        portal_closed_rx: None,
        node_id: 0,
        width,
        height,
        is_monitor: true,
        position,
        portal_size: portal_size.or(Some((i32::from(width), i32::from(height)))),
        is_x11: true,
    })
}

/// Non-Linux screen-capture session initializer (macOS AVFoundation / Windows D3D11).
#[cfg(not(target_os = "linux"))]
pub async fn request_wayland_screencast() -> Result<ScreenCastSession> {
    request_wayland_screencast_with_parent(None).await
}

#[cfg(not(target_os = "linux"))]
pub async fn request_wayland_screencast_with_parent(
    parent_window_id: Option<String>,
) -> Result<ScreenCastSession> {
    request_wayland_screencast_with_parent_and_x11_rect(parent_window_id, None).await
}

#[cfg(not(target_os = "linux"))]
pub async fn request_wayland_screencast_with_parent_and_x11_rect(
    _parent_window_id: Option<String>,
    _x11_monitor_rect: Option<(i32, i32, i32, i32)>,
) -> Result<ScreenCastSession> {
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
        is_x11: false,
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

    #[test]
    fn x11_crop_bounds_computes_inclusive_rect_and_gates_on_is_x11() {
        let Some(mut sess) =
            ScreenCastSession::synthetic_monitor_for_test(1920, 1080, Some((1920, 0)))
        else {
            return;
        };
        // Wayland portal session must not apply X11 crop bounds
        assert!(!sess.is_x11);
        assert_eq!(sess.x11_crop_bounds(), None);

        // X11 fallback session computes inclusive `(startx, starty, endx, endy)`
        sess.is_x11 = true;
        sess.portal_size = Some((2560, 1440));
        assert_eq!(sess.x11_crop_bounds(), Some((1920, 0, 4479, 1439)));

        // Non-positive dimensions return None instead of underflowing
        sess.portal_size = Some((0, 1080));
        assert_eq!(sess.x11_crop_bounds(), None);
    }
}
