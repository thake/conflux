//! Pure-Rust outbound RDP screen sharer powered by `ironrdp-server` + GStreamer PipeWire.
//!
//! Captures RGBA frames from a Wayland `xdg-desktop-portal` ScreenCast PipeWire node
//! (or a synthetic test pattern for headless verification) and serves them over the
//! Skype for Business `applicationSharing` (`sharer` role) SRTP `x-data` byte stream.
//!
//! Skype for Business 2019's Application Sharing MCU negotiates 16bpp (`pref_bits_per_pix = 16`,
//! `NO_BITMAP_COMPRESSION_HDR`) and expects `TS_SURFCMD_FRAME_MARKER` (`Begin`/`End`) around
//! each frame's Fast-Path Bitmap updates. `ironrdp-server` handles the RDP connection sequence,
//! `encomsp` (`[MS-RDPEMC]`) virtual channel, and `Deactivation-Reactivation` desktop resize,
//! while dirty `64×64` tiles are encoded as bottom-up 16bpp RGB565 Fast-Path Bitmap PDUs.

use std::net::SocketAddr;

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_video::VideoFrameExt;
use ironrdp::pdu::PduResult;
use ironrdp::pdu::gcc::ChannelName;
use ironrdp::pdu::surface_commands::{FrameAction, FrameMarkerPdu, SurfaceCommand};
use ironrdp::svc::{SvcMessage, SvcProcessor, impl_as_any};
use ironrdp_server::{
    Acceptor, DesktopSize, DisplayContext, DisplayUpdate, RdpServer, RdpServerDisplay,
    RdpServerDisplayUpdates, ServerResult, StaticChannelFactory,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tracing::{info, warn};

use crate::rdp_viewer::RdpFrame;
use conflux_media::error::{MediaError, Result};

const TILE_SIZE: usize = 64;

/// Captures live RGBA frames from either a Wayland PipeWire ScreenCast stream or a
/// GStreamer `videotestsrc` pattern, pushing them into an `mpsc::Receiver<RdpFrame>`.
pub struct ScreenCaptureSource {
    pipeline: gst::Pipeline,
    pub width: u16,
    pub height: u16,
    on_stream_ended: conflux_media::pipeline::StreamEndedCallbackSlot,
    /// Retains the Wayland portal PipeWire FD (if any) until *after* `pipeline` is stopped.
    #[cfg(target_os = "linux")]
    #[allow(dead_code)]
    portal_fd_owner: std::sync::Mutex<Option<std::sync::Arc<std::os::fd::OwnedFd>>>,
}

impl ScreenCaptureSource {
    /// Starts capturing RGBA frames from an `ashpd` Wayland ScreenCast PipeWire node.
    pub fn new_pipewire(
        pipewire_fd: i32,
        node_id: u32,
        width: u16,
        height: u16,
    ) -> Result<(Self, mpsc::Receiver<RdpFrame>)> {
        let src_desc = conflux_media::platform::screen_capture_source_desc(pipewire_fd, node_id);
        let launch = format!(
            "{src_desc} \
             ! videorate drop-only=true ! video/x-raw,framerate=10/1 \
             ! videoconvert ! videoscale add-borders=true \
             ! video/x-raw,format=RGBA,width={width},height={height} \
             ! appsink name=sink max-buffers=2 drop=true sync=false"
        );
        Self::from_launch(&launch, width, height, true)
    }

    /// Starts capturing RGBA frames from X11 (`ximagesrc`) when Wayland portal ScreenCast is
    /// unavailable (XFCE, MATE, Cinnamon, i3/X11), optionally cropping to a single monitor
    /// `(startx, starty, endx, endy)` so multi-monitor desktops never leak secondary screens.
    pub fn new_x11(
        width: u16,
        height: u16,
        crop: Option<(u32, u32, u32, u32)>,
    ) -> Result<(Self, mpsc::Receiver<RdpFrame>)> {
        let crop_props = match crop {
            Some((sx, sy, ex, ey)) => format!("startx={sx} starty={sy} endx={ex} endy={ey} "),
            None => String::new(),
        };
        let launch = format!(
            "ximagesrc use-damage=true show-pointer=true do-timestamp=true {crop_props}\
             ! videorate drop-only=true ! video/x-raw,framerate=10/1 \
             ! videoconvert ! videoscale add-borders=true \
             ! video/x-raw,format=RGBA,width={width},height={height} \
             ! appsink name=sink max-buffers=2 drop=true sync=false"
        );
        Self::from_launch(&launch, width, height, false)
    }

    /// Starts capturing synthetic RGBA test frames (e.g. `"smpte"` or `"ball"`) for
    /// headless CLI testing without a Wayland portal picker.
    pub fn new_test_pattern(
        pattern: &str,
        width: u16,
        height: u16,
    ) -> Result<(Self, mpsc::Receiver<RdpFrame>)> {
        let launch = format!(
            "videotestsrc is-live=true pattern={pattern} \
             ! video/x-raw,format=RGBA,width={width},height={height},framerate=5/1 \
             ! appsink name=sink max-buffers=2 drop=true sync=true"
        );
        Self::from_launch(&launch, width, height, false)
    }

    fn from_launch(
        launch: &str,
        width: u16,
        height: u16,
        is_pipewire: bool,
    ) -> Result<(Self, mpsc::Receiver<RdpFrame>)> {
        gst::init()?;
        let elem = gst::parse::launch(launch)?;
        let pipeline = elem.downcast::<gst::Pipeline>().map_err(|_| {
            MediaError::Pipeline("screen capture pipeline is not a gst::Pipeline".into())
        })?;
        let on_stream_ended = conflux_media::pipeline::new_stream_ended_slot();
        let start_guard = if is_pipewire {
            conflux_media::pipeline::PipelineStartGuard::new_with_stream_end(
                &pipeline,
                "sfb-rdp-screen-capture",
                std::sync::Arc::clone(&on_stream_ended),
                true,
            )
        } else {
            conflux_media::pipeline::PipelineStartGuard::new(&pipeline, "sfb-rdp-screen-capture")
        };

        let sink = pipeline
            .by_name("sink")
            .ok_or_else(|| MediaError::Pipeline("missing appsink 'sink'".into()))?
            .downcast::<gst_app::AppSink>()
            .map_err(|_| MediaError::Pipeline("element 'sink' is not an AppSink".into()))?;

        let (tx, rx) = mpsc::channel::<RdpFrame>(2);
        let w = width as u32;
        let h = height as u32;
        let row_bytes = (w as usize) * 4;
        let expected = row_bytes * (h as usize);
        let startup_complete_cb = start_guard.startup_complete_flag();

        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |appsink| {
                    if let Some(ref flag) = startup_complete_cb {
                        flag.store(true, std::sync::atomic::Ordering::Release);
                    }
                    let sample = appsink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let caps = sample.caps().ok_or(gst::FlowError::Error)?;
                    let info = gstreamer_video::VideoInfo::from_caps(caps)
                        .map_err(|_| gst::FlowError::Error)?;
                    let buffer = sample.buffer().ok_or(gst::FlowError::Error)?;
                    let vframe =
                        gstreamer_video::VideoFrameRef::from_buffer_ref_readable(buffer, &info)
                            .map_err(|_| gst::FlowError::Error)?;
                    let Ok(stride) = usize::try_from(vframe.plane_stride()[0]) else {
                        return Ok(gst::FlowSuccess::Ok);
                    };
                    let src_data = vframe.plane_data(0).map_err(|_| gst::FlowError::Error)?;
                    if stride >= row_bytes
                        && src_data.len() >= (h as usize).saturating_sub(1) * stride + row_bytes
                        && let Ok(permit) = tx.try_reserve()
                    {
                        let rgba = if stride == row_bytes {
                            src_data[..expected].to_vec()
                        } else {
                            let mut packed = vec![0u8; expected];
                            for y in 0..(h as usize) {
                                let s = y * stride;
                                let d = y * row_bytes;
                                packed[d..d + row_bytes]
                                    .copy_from_slice(&src_data[s..s + row_bytes]);
                            }
                            packed
                        };
                        permit.send(RdpFrame {
                            width: w,
                            height: h,
                            rgba,
                        });
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );

        pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| MediaError::Pipeline(format!("failed to start screen capture: {e}")))?;
        let _ = start_guard.disarm_deferred();
        info!(
            width,
            height, "Started RGBA screen capture pipeline for RDP sharing"
        );
        Ok((
            Self {
                pipeline,
                width,
                height,
                on_stream_ended,
                #[cfg(target_os = "linux")]
                portal_fd_owner: std::sync::Mutex::new(None),
            },
            rx,
        ))
    }

    /// Retains ownership of the portal PipeWire FD until after `ScreenCaptureSource` stops and drops.
    #[cfg(target_os = "linux")]
    pub fn set_portal_fd_owner(&self, fd: std::sync::Arc<std::os::fd::OwnedFd>) {
        if let Ok(mut guard) = self.portal_fd_owner.lock() {
            *guard = Some(fd);
        }
    }

    /// Registers a one-shot callback invoked when an external desktop-shell stop terminates the
    /// PipeWire screen-share stream.
    pub fn set_on_stream_ended<F: FnOnce() + Send + 'static>(&self, cb: F) {
        conflux_media::pipeline::register_stream_ended_callback(&self.on_stream_ended, cb);
    }

    pub fn stop(&self) {
        conflux_media::pipeline::clear_stream_ended_callback(&self.on_stream_ended);
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

impl Drop for ScreenCaptureSource {
    fn drop(&mut self) {
        self.stop();
    }
}

struct SharedDisplay {
    width: u16,
    height: u16,
    needs_resize: bool,
    frame_rx: std::sync::Arc<tokio::sync::Mutex<mpsc::Receiver<RdpFrame>>>,
    xdata_tx: mpsc::Sender<Vec<u8>>,
}

struct SharedDisplayUpdates {
    target_width: u16,
    target_height: u16,
    send_resize_first: bool,
    frame_rx: std::sync::Arc<tokio::sync::Mutex<mpsc::Receiver<RdpFrame>>>,
    xdata_tx: mpsc::Sender<Vec<u8>>,
    prev_rgba: Vec<u8>,
    frame_id: u32,
    sent_frames: u64,
}

#[async_trait::async_trait]
impl RdpServerDisplayUpdates for SharedDisplayUpdates {
    async fn next_update(&mut self) -> ServerResult<Option<DisplayUpdate>> {
        if self.send_resize_first {
            self.send_resize_first = false;
            info!(
                width = self.target_width,
                height = self.target_height,
                "Triggering RDP Deactivation-Reactivation Resize to match shared desktop size"
            );
            return Ok(Some(DisplayUpdate::Resize(DesktopSize {
                width: self.target_width,
                height: self.target_height,
            })));
        }

        // Stream 16bpp RGB565 tiled Fast-Path Bitmap updates directly to the SfB MCU
        // wrapped in TS_SURFCMD_FRAME_MARKER (Begin/End).
        // Brief initial yield so ironrdp-server's activation PDUs flush through tx_bridge first.
        if self.sent_frames == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }

        loop {
            let frame = {
                let mut rx = self.frame_rx.lock().await;
                rx.recv().await
            };
            let Some(frame) = frame else {
                return Ok(None);
            };
            let w = frame.width as usize;
            let h = frame.height as usize;
            if w == 0 || h == 0 || frame.rgba.len() < w * h * 4 {
                continue;
            }
            if w != self.target_width as usize || h != self.target_height as usize {
                continue;
            }

            let full_refresh = self.prev_rgba.len() != frame.rgba.len();
            let mut dirty_tiles = Vec::new();
            let tiles_x = w.div_ceil(TILE_SIZE);
            let tiles_y = h.div_ceil(TILE_SIZE);
            for ty in 0..tiles_y {
                let y0 = ty * TILE_SIZE;
                let th = (h - y0).min(TILE_SIZE);
                for tx in 0..tiles_x {
                    let x0 = tx * TILE_SIZE;
                    let tw = (w - x0).min(TILE_SIZE);
                    if full_refresh || tile_changed(&self.prev_rgba, &frame.rgba, w, x0, y0, tw, th)
                    {
                        dirty_tiles.push((x0, y0, tw, th));
                    }
                }
            }

            if dirty_tiles.is_empty() {
                continue;
            }

            self.sent_frames += 1;
            if self.sent_frames == 1 || self.sent_frames.is_multiple_of(30) {
                info!(
                    frames = self.sent_frames,
                    width = w,
                    height = h,
                    dirty_tiles = dirty_tiles.len(),
                    "Sending outbound 16bpp RDP screen-share frame"
                );
            }

            let fid = self.frame_id;
            self.frame_id = self.frame_id.wrapping_add(1);

            if self
                .xdata_tx
                .send(encode_fastpath_frame_marker(FrameAction::Begin, fid))
                .await
                .is_err()
            {
                return Ok(None);
            }

            // Pack multiple RLE-compressed 16bpp tiles into unfragmented (<14 KB) Fast-Path Bitmap PDUs,
            // reusing scratch buffers to avoid ~1,500 heap allocations per 1080p frame.
            let mut pixels_scratch = Vec::<u16>::with_capacity(64 * 64);
            let mut rle_scratch = Vec::<u8>::with_capacity(64 * 64 * 2);
            let mut body = Vec::<u8>::with_capacity(16 * 1024);
            let mut rect_count: u16 = 0;
            body.extend_from_slice(&1u16.to_le_bytes()); // updateType = UPDATETYPE_BITMAP
            body.extend_from_slice(&0u16.to_le_bytes()); // placeholder numberRectangles

            for (x0, y0, tw, th) in dirty_tiles {
                let start_len = body.len();
                append_16bpp_tile_record(
                    &frame.rgba,
                    w,
                    x0,
                    y0,
                    tw,
                    th,
                    &mut pixels_scratch,
                    &mut rle_scratch,
                    &mut body,
                );
                if rect_count > 0 && body.len() > 14_000 {
                    // Flush everything before the just-appended tile, then move that tile to the new batch.
                    body[2..4].copy_from_slice(&rect_count.to_le_bytes());
                    let pdu = wrap_fastpath_single(0x01, &body[..start_len]);
                    if self.xdata_tx.send(pdu).await.is_err() {
                        return Ok(None);
                    }
                    let tile_len = body.len() - start_len;
                    body.copy_within(start_len.., 4);
                    body.truncate(4 + tile_len);
                    body[0..2].copy_from_slice(&1u16.to_le_bytes());
                    rect_count = 1;
                } else {
                    rect_count += 1;
                }
            }
            if rect_count > 0 {
                body[2..4].copy_from_slice(&rect_count.to_le_bytes());
                let pdu = wrap_fastpath_single(0x01, &body);
                if self.xdata_tx.send(pdu).await.is_err() {
                    return Ok(None);
                }
            }

            if self
                .xdata_tx
                .send(encode_fastpath_frame_marker(FrameAction::End, fid))
                .await
                .is_err()
            {
                return Ok(None);
            }

            self.prev_rgba = frame.rgba;
        }
    }
}

#[async_trait::async_trait]
impl RdpServerDisplay for SharedDisplay {
    async fn size(&mut self) -> DesktopSize {
        DesktopSize {
            width: self.width,
            height: self.height,
        }
    }

    async fn request_initial_size(&mut self, client_size: DesktopSize) -> DesktopSize {
        if client_size.width != self.width || client_size.height != self.height {
            info!(
                client_w = client_size.width,
                client_h = client_size.height,
                target_w = self.width,
                target_h = self.height,
                "Client initial size differs from shared screen — will issue RDP Resize after activation"
            );
            self.needs_resize = true;
            client_size
        } else {
            self.needs_resize = false;
            client_size
        }
    }

    async fn updates(
        &mut self,
        _ctx: DisplayContext,
    ) -> ServerResult<Box<dyn RdpServerDisplayUpdates>> {
        let send_resize_first = self.needs_resize;
        self.needs_resize = false;
        Ok(Box::new(SharedDisplayUpdates {
            target_width: self.width,
            target_height: self.height,
            send_resize_first,
            frame_rx: std::sync::Arc::clone(&self.frame_rx),
            xdata_tx: self.xdata_tx.clone(),
            prev_rgba: Vec::new(),
            frame_id: 1,
            sent_frames: 0,
        }))
    }
}

#[derive(Debug)]
struct EncomspProcessor;

impl_as_any!(EncomspProcessor);
impl ironrdp::svc::SvcServerProcessor for EncomspProcessor {}

impl SvcProcessor for EncomspProcessor {
    fn channel_name(&self) -> ChannelName {
        ChannelName::from_static(b"encomsp\0")
    }

    fn start(&mut self) -> PduResult<Vec<SvcMessage>> {
        // [MS-RDPEMC] OD_FILTER_STATE_UPDATED (type=1, len=5, flags=0 = filter disabled / full desktop)
        // + OD_GRAPHICS_STREAM_RESUMED (type=11, len=4)
        Ok(vec![
            SvcMessage::from(vec![0x01, 0x00, 0x05, 0x00, 0x00]),
            SvcMessage::from(vec![0x0B, 0x00, 0x04, 0x00]),
        ])
    }

    fn process(&mut self, _payload: &[u8]) -> PduResult<Vec<SvcMessage>> {
        Ok(Vec::new())
    }
}

struct EncomspFactory;

impl StaticChannelFactory for EncomspFactory {
    fn attach(&self, acceptor: &mut Acceptor) {
        acceptor.attach_static_channel(EncomspProcessor);
    }
}

/// Spawns an `ironrdp-server` RDP screen-sharer bound to a bidirectional SfB `x-data`
/// SRTP byte stream (`xdata_tx` / `xdata_rx`), streaming RGBA frames from `frame_rx`.
///
/// Runs `RdpServer` (which is `!Send`) on a dedicated current-thread Tokio runtime,
/// and cancels it cleanly when the returned `JoinHandle` is aborted.
pub fn spawn_rdp_sharer(
    xdata_tx: mpsc::Sender<Vec<u8>>,
    mut xdata_rx: mpsc::Receiver<Vec<u8>>,
    frame_rx: mpsc::Receiver<RdpFrame>,
    width: u16,
    height: u16,
) -> tokio::task::JoinHandle<()> {
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    match std::thread::Builder::new()
        .name("sfb-rdp-sharer".into())
        .spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                warn!("Failed to build current-thread runtime for IronRDP server");
                return;
            };
            let local = tokio::task::LocalSet::new();
            rt.block_on(local.run_until(async move {
                let (rdp_stream, bridge_stream) = tokio::io::duplex(256 * 1024);
                let (mut bridge_rx, mut bridge_tx) = tokio::io::split(bridge_stream);
                let display_xdata_tx = xdata_tx.clone();

                let rx_bridge = tokio::task::spawn_local(async move {
                    while let Some(chunk) = xdata_rx.recv().await {
                        if bridge_tx.write_all(&chunk).await.is_err() {
                            break;
                        }
                    }
                });

                // Frame ironrdp-server's outgoing PDUs so each PDU is delivered atomically
                // into xdata_tx without interleaving with our 16bpp Fast-Path Bitmap PDUs.
                let tx_bridge = tokio::task::spawn_local(async move {
                    const MAX_PENDING_BYTES: usize = 16 * 1024 * 1024;
                    let mut buf = vec![0u8; 32 * 1024];
                    let mut pending = Vec::<u8>::with_capacity(64 * 1024);
                    loop {
                        match bridge_rx.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                if pending.len().saturating_add(n) > MAX_PENDING_BYTES {
                                    warn!(
                                        pending_bytes = pending.len(),
                                        "Oversized RDP sharer TX framing buffer (>16 MiB); closing bridge"
                                    );
                                    break;
                                }
                                pending.extend_from_slice(&buf[..n]);
                                let mut pos = 0usize;
                                while let Ok(Some(info)) = ironrdp::pdu::find_size(&pending[pos..])
                                {
                                    if pending.len() - pos < info.length {
                                        break;
                                    }
                                    let pdu = pending[pos..pos + info.length].to_vec();
                                    pos += info.length;
                                    if xdata_tx.send(pdu).await.is_err() {
                                        return;
                                    }
                                }
                                if pos > 0 {
                                    if pos >= pending.len() {
                                        pending.clear();
                                        if pending.capacity() > 256 * 1024 {
                                            pending.shrink_to(64 * 1024);
                                        }
                                    } else {
                                        pending.drain(..pos);
                                    }
                                }
                            }
                        }
                    }
                });

                let display = SharedDisplay {
                    width,
                    height,
                    needs_resize: false,
                    frame_rx: std::sync::Arc::new(tokio::sync::Mutex::new(frame_rx)),
                    xdata_tx: display_xdata_tx,
                };
                let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
                let mut server = RdpServer::builder()
                    .with_addr(addr)
                    .with_no_security()
                    .with_no_input()
                    .with_display_handler(display)
                    .with_static_channel_factory(Box::new(EncomspFactory))
                    .build();

                info!(width, height, "Starting IronRDP server over SfB x-data stream (sharer role)");
                tokio::select! {
                    res = server.run_connection(rdp_stream) => {
                        match res {
                            Ok(()) => info!("IronRDP screen-sharing session ended cleanly"),
                            Err(e) => warn!(error = ?e, "IronRDP screen-sharing session ended with error"),
                        }
                    }
                    _ = stop_rx => {
                        info!("IronRDP screen-sharing server stopped by caller");
                    }
                }

                rx_bridge.abort();
                tx_bridge.abort();
            }));
        })
    {
        Ok(_) => {}
        Err(e) => {
            warn!(error = %e, "Failed to spawn sfb-rdp-sharer OS thread");
            return tokio::spawn(async {});
        }
    }

    // Keep stop_tx alive inside a lightweight tokio task; aborting this JoinHandle drops
    // stop_tx (waking stop_rx), while a natural RDP server exit drops stop_rx and resolves
    // `stop_tx.closed().await` so the task never lingers.
    tokio::spawn(async move {
        let mut guard = stop_tx;
        guard.closed().await;
    })
}

fn tile_changed(
    prev: &[u8],
    curr: &[u8],
    frame_w: usize,
    x0: usize,
    y0: usize,
    tw: usize,
    th: usize,
) -> bool {
    let row_bytes = tw * 4;
    for dy in 0..th {
        let off = ((y0 + dy) * frame_w + x0) * 4;
        if prev[off..off + row_bytes] != curr[off..off + row_bytes] {
            return true;
        }
    }
    false
}

fn encode_fastpath_frame_marker(action: FrameAction, frame_id: u32) -> Vec<u8> {
    let cmd = SurfaceCommand::FrameMarker(FrameMarkerPdu {
        frame_action: action,
        frame_id: Some(frame_id),
    });
    let body = ironrdp::pdu::encode_vec(&cmd).unwrap_or_default();
    wrap_fastpath_single(0x04, &body)
}

fn wrap_fastpath_single(update_code: u8, body: &[u8]) -> Vec<u8> {
    let payload_len = 3 + body.len();
    let total_len = if payload_len + 2 < 128 {
        payload_len + 2
    } else {
        payload_len + 3
    };
    let mut out = Vec::with_capacity(total_len);
    out.push(0x00); // Fast-Path action=0, flags=0
    if total_len < 128 {
        out.push(total_len as u8);
    } else {
        out.push(((total_len >> 8) as u8) | 0x80);
        out.push((total_len & 0xFF) as u8);
    }
    out.push(update_code & 0x0F); // fragmentation=SINGLE
    out.extend_from_slice(&(body.len() as u16).to_le_bytes());
    out.extend_from_slice(body);
    out
}

/// Encodes a slice of 16bpp RGB565 pixels (bottom-up row order) using `[MS-RDPBCGR]`
/// §3.1.9.1.2 Interleaved RLE (`COLOR_RUN` + `COLOR_IMAGE` opcodes) into `out`.
fn encode_16bpp_rle_into(pixels: &[u16], out: &mut Vec<u8>) {
    out.clear();
    let n = pixels.len();
    let mut i = 0;

    while i < n {
        // Measure identical-pixel run length starting at `i`
        let px = pixels[i];
        let mut run = 1;
        while i + run < n && pixels[i + run] == px && run < 65535 {
            run += 1;
        }

        if run >= 2 {
            if run <= 31 {
                out.push(0x60 | (run as u8)); // REGULAR_COLOR_RUN
            } else if run <= 287 {
                out.push(0x60);
                out.push((run - 32) as u8);
            } else {
                out.push(0xF3); // MEGA_MEGA_COLOR_RUN
                out.extend_from_slice(&(run as u16).to_le_bytes());
            }
            out.extend_from_slice(&px.to_le_bytes());
            i += run;
        } else {
            // Collect literal pixels until a run of >= 2 identical pixels starts
            let lit_start = i;
            i += 1;
            while i < n && (i - lit_start) < 65535 {
                if i + 1 < n && pixels[i] == pixels[i + 1] {
                    break;
                }
                i += 1;
            }
            let lit_len = i - lit_start;
            if lit_len <= 31 {
                out.push(0x80 | (lit_len as u8)); // REGULAR_COLOR_IMAGE
            } else if lit_len <= 287 {
                out.push(0x80);
                out.push((lit_len - 32) as u8);
            } else {
                out.push(0xF4); // MEGA_MEGA_COLOR_IMAGE
                out.extend_from_slice(&(lit_len as u16).to_le_bytes());
            }
            for &p in &pixels[lit_start..i] {
                out.extend_from_slice(&p.to_le_bytes());
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn encode_16bpp_rle(pixels: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(pixels.len());
    encode_16bpp_rle_into(pixels, &mut out);
    out
}

/// Appends a single `tw × th` RGBA tile at `(x0, y0)` as a `TS_BITMAP_DATA` record
/// directly into `rec`, reusing `pixels` and `rle` scratch buffers across tiles.
#[allow(clippy::too_many_arguments)]
fn append_16bpp_tile_record(
    rgba: &[u8],
    frame_w: usize,
    x0: usize,
    y0: usize,
    tw: usize,
    th: usize,
    pixels: &mut Vec<u16>,
    rle: &mut Vec<u8>,
    rec: &mut Vec<u8>,
) {
    // Convert tile to bottom-up 16bpp RGB565 (MS-RDPBCGR §2.2.9.1.1.3.1.2.2)
    pixels.clear();
    for dy in (0..th).rev() {
        let row_off = ((y0 + dy) * frame_w + x0) * 4;
        for dx in 0..tw {
            let p = row_off + dx * 4;
            let r = rgba[p] as u16;
            let g = rgba[p + 1] as u16;
            let b = rgba[p + 2] as u16;
            pixels.push(((r & 0xF8) << 8) | ((g & 0xFC) << 3) | (b >> 3));
        }
    }

    let raw_len = pixels.len() * 2;
    encode_16bpp_rle_into(pixels, rle);
    let use_rle = rle.len() < raw_len;
    // 0x0401 = BITMAP_COMPRESSION (0x0001) | NO_BITMAP_COMPRESSION_HDR (0x0400)
    let (flags, data_len) = if use_rle {
        (0x0401u16, rle.len())
    } else {
        (0x0000u16, raw_len)
    };

    rec.reserve(18 + data_len);
    rec.extend_from_slice(&(x0 as u16).to_le_bytes()); // destLeft
    rec.extend_from_slice(&(y0 as u16).to_le_bytes()); // destTop
    rec.extend_from_slice(&((x0 + tw - 1) as u16).to_le_bytes()); // destRight (inclusive)
    rec.extend_from_slice(&((y0 + th - 1) as u16).to_le_bytes()); // destBottom (inclusive)
    rec.extend_from_slice(&(tw as u16).to_le_bytes()); // width
    rec.extend_from_slice(&(th as u16).to_le_bytes()); // height
    rec.extend_from_slice(&16u16.to_le_bytes()); // bitsPerPixel = 16
    rec.extend_from_slice(&flags.to_le_bytes()); // flags
    rec.extend_from_slice(&(data_len as u16).to_le_bytes()); // bitmapLength
    if use_rle {
        rec.extend_from_slice(rle);
    } else {
        for &px in pixels.iter() {
            rec.extend_from_slice(&px.to_le_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rle_16bpp_roundtrips_via_ironrdp_decompressor() {
        // Mix of long runs (>287), medium runs (32..287), short runs (2..31), and random-ish literals
        let w = 64usize;
        let h = 64usize;
        let mut pixels = vec![0u16; w * h];
        pixels[0..500].fill(0xF800); // long red run (MEGA_MEGA_COLOR_RUN)
        pixels[500..620].fill(0x07E0); // medium green run (extended REGULAR_COLOR_RUN)
        pixels[620..635].fill(0x001F); // short blue run (REGULAR_COLOR_RUN)
        for (i, px) in pixels[635..1100].iter_mut().enumerate() {
            *px = (((i + 635) * 73) & 0xFFFF) as u16; // literals (>287 -> MEGA_MEGA_COLOR_IMAGE)
        }
        pixels[1100..(w * h)].fill(0xFFFF); // white run

        let rle = encode_16bpp_rle(&pixels);
        assert!(
            rle.len() < pixels.len(),
            "expected >2x RLE compression, got {} vs {} raw bytes",
            rle.len(),
            pixels.len() * 2
        );

        let mut decoded = Vec::new();
        ironrdp::graphics::rle::decompress_16_bpp(&rle, &mut decoded, w, h)
            .expect("ironrdp decompress_16_bpp should succeed");
        let expected: Vec<u8> = pixels.iter().flat_map(|p| p.to_le_bytes()).collect();
        assert_eq!(decoded, expected);
    }

    #[test]
    fn captures_synthetic_rgba_frame_from_gstreamer() {
        let (src, mut rx) = ScreenCaptureSource::new_test_pattern("smpte", 320, 180)
            .expect("start synthetic screen capture");
        let rt = tokio::runtime::Runtime::new().unwrap();
        let frame = rt
            .block_on(async {
                tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv()).await
            })
            .expect("timeout waiting for RGBA frame")
            .expect("frame channel closed");
        assert_eq!(frame.width, 320);
        assert_eq!(frame.height, 180);
        assert_eq!(frame.rgba.len(), 320 * 180 * 4);
        src.stop();
    }

    #[test]
    fn loopback_sharer_to_viewer_decodes_non_black_smpte() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let (s2v_tx, s2v_rx) = mpsc::channel::<Vec<u8>>(512);
            let (v2s_tx, v2s_rx) = mpsc::channel::<Vec<u8>>(512);
            let (in_frame_tx, in_frame_rx) = mpsc::channel::<RdpFrame>(4);

            // Bright red/green/blue vertical stripes at 640x360.
            let w: u16 = 640;
            let h: u16 = 360;
            let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
            for y in 0..h as usize {
                for x in 0..w as usize {
                    let i = (y * (w as usize) + x) * 4;
                    if x < 213 {
                        rgba[i] = 240;
                        rgba[i + 1] = 20;
                        rgba[i + 2] = 20;
                        rgba[i + 3] = 255;
                    } else if x < 426 {
                        rgba[i] = 20;
                        rgba[i + 1] = 240;
                        rgba[i + 2] = 20;
                        rgba[i + 3] = 255;
                    } else {
                        rgba[i] = 20;
                        rgba[i + 1] = 20;
                        rgba[i + 2] = 240;
                        rgba[i + 3] = 255;
                    }
                }
            }
            let frame = RdpFrame {
                width: w as u32,
                height: h as u32,
                rgba,
            };

            let sharer = spawn_rdp_sharer(s2v_tx, v2s_rx, in_frame_rx, w, h);
            let (mut out_rx, viewer) = crate::rdp_viewer::spawn_rdp_viewer(
                v2s_tx,
                s2v_rx,
                "127.0.0.1:3389".parse().unwrap(),
            );

            let feeder = tokio::spawn(async move {
                for _ in 0..10 {
                    let _ = in_frame_tx.send(frame.clone()).await;
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                }
            });

            // Collect decoded frames until we see all 3 stripes painted
            let mut last = None;
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
            while tokio::time::Instant::now() < deadline {
                if let Ok(Some(f)) =
                    tokio::time::timeout(std::time::Duration::from_millis(500), out_rx.recv()).await
                {
                    let max_r = f
                        .rgba
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|p| p[0])
                        .max()
                        .unwrap_or(0);
                    let max_g = f
                        .rgba
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|p| p[1])
                        .max()
                        .unwrap_or(0);
                    let max_b = f
                        .rgba
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|p| p[2])
                        .max()
                        .unwrap_or(0);
                    last = Some((f.width, f.height, max_r, max_g, max_b));
                    if max_r > 200 && max_g > 200 && max_b > 200 {
                        break;
                    }
                }
            }

            feeder.abort();
            sharer.abort();
            viewer.abort();

            let (dw, dh, max_r, max_g, max_b) = last.expect("viewer did not emit any frame");
            assert_eq!(dw, w as u32);
            assert_eq!(dh, h as u32);
            assert!(
                max_r > 200 && max_g > 200 && max_b > 200,
                "expected colorful RGB stripes, got max RGB=({max_r}, {max_g}, {max_b})"
            );
        });
    }
}
