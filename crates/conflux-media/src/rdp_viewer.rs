//! Pure-Rust sans-I/O RDP screen-share viewer powered by `ironrdp`.
//!
//! Consumes decrypted Skype for Business `applicationSharing` `x-data` (`PT=127`)
//! byte chunks, runs the standard RDP (`PROTOCOL_RDP`, `ENCRYPTION_LEVEL_NONE`)
//! connection sequence over the already-SRTP-encrypted channel, and emits decoded
//! RGBA32 desktop frames for GTK4 rendering.

use std::net::SocketAddr;

use ironrdp::connector::connection_activation::ConnectionActivationState;
use ironrdp::connector::{
    BitmapConfig, ClientConnector, ClientConnectorState, Config, Credentials, DesktopSize,
    Sequence as _, Written,
};
use ironrdp::core::WriteBuf;
use ironrdp::graphics::image_processing::PixelFormat;
use ironrdp::pdu::Action;
use ironrdp::pdu::gcc::{ConnectionType, KeyboardType, RdpVersion};
use ironrdp::pdu::rdp::capability_sets::{BitmapCodecs, MajorPlatformType, RailSupportLevel};
use ironrdp::pdu::rdp::client_info::{CompressionType, PerformanceFlags, TimezoneInfo};
use ironrdp::pdu::rdp::headers::ShareControlPdu;
use ironrdp::session::image::DecodedImage;
use ironrdp::session::{ActiveStageBuilder, ActiveStageOutput, DrawingOrdersConfig};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

/// Maximum buffered unframed x-data bytes before terminating the viewer (16 MiB).
pub const MAX_RDP_RX_BUF_BYTES: usize = 16 * 1024 * 1024;
/// Maximum accepted remote RDP desktop dimensions (4K UHD) so a malformed or hostile
/// `desktop_size` (e.g. `65535×65535`) cannot trigger a 16 GiB framebuffer allocation.
pub const MAX_RDP_DESKTOP_WIDTH: u16 = 4096;
pub const MAX_RDP_DESKTOP_HEIGHT: u16 = 2160;

/// Validates that a peer-advertised RDP desktop size is within safe memory bounds.
pub fn is_valid_rdp_desktop_size(width: u16, height: u16) -> bool {
    width > 0 && height > 0 && width <= MAX_RDP_DESKTOP_WIDTH && height <= MAX_RDP_DESKTOP_HEIGHT
}

/// A decoded RGBA32 screen-share frame ready for GTK4 `gdk::MemoryTexture`.
#[derive(Debug, Clone)]
pub struct RdpFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Builds an `ironrdp` client config suitable for Skype for Business RDP
/// `applicationSharing` (unencrypted RDP over SRTP `x-data`, viewer-only).
pub fn build_sfb_rdp_config() -> Config {
    #[allow(deprecated)]
    Config {
        desktop_size: DesktopSize {
            width: 1280,
            height: 720,
        },
        monitor_layout: None,
        desktop_scale_factor: 0,
        desktop_physical_size: None,
        desktop_orientation: None,
        device_scale_factor: None,
        monitor_extended_layout: None,
        relative_mouse_input: false,
        enable_tls: false,
        enable_credssp: false,
        enable_standard_rdp_security: true,
        credentials: Credentials::UsernamePassword {
            username: String::new(),
            password: String::new(),
        },
        domain: None,
        client_build: 0,
        client_name: "conflux".to_string(),
        keyboard_type: KeyboardType::IBM_ENHANCED,
        keyboard_subtype: 0,
        keyboard_functional_keys_count: 12,
        keyboard_layout: 0x0409,
        connection_type: ConnectionType::Lan,
        ime_file_name: String::new(),
        bitmap: Some(BitmapConfig {
            lossy_compression: true,
            color_depth: 32,
            codecs: BitmapCodecs(Vec::new()),
            drawing_orders: true,
        }),
        dig_product_id: String::new(),
        client_dir: String::new(),
        alternate_shell: String::new(),
        work_dir: String::new(),
        remote_application_mode: false,
        rail_support_level: RailSupportLevel::empty(),
        platform: MajorPlatformType::UNIX,
        hardware_id: None,
        request_data: None,
        autologon: false,
        enable_audio_playback: false,
        enable_audio_capture: false,
        audio_playback_mode: None,
        performance_flags: PerformanceFlags::default(),
        license_cache: None,
        timezone_info: TimezoneInfo::default(),
        compression_type: Some(CompressionType::Rdp61),
        enable_server_pointer: false,
        pointer_software_rendering: false,
        multitransport_flags: None,
        support_dyn_vc_gfx_protocol: false,
        rdp_version: RdpVersion::V5_PLUS,
    }
}

/// Spawns an async RDP viewer task bound to a bidirectional `x-data` byte channel.
/// Returns a receiver of decoded `RdpFrame`s and the task handle.
pub fn spawn_rdp_viewer(
    xdata_tx: mpsc::Sender<Vec<u8>>,
    mut xdata_rx: mpsc::Receiver<Vec<u8>>,
    client_addr: SocketAddr,
) -> (mpsc::Receiver<RdpFrame>, tokio::task::JoinHandle<()>) {
    let (frame_tx, frame_rx) = mpsc::channel::<RdpFrame>(4);

    let handle = tokio::spawn(async move {
        let mut connector = ClientConnector::new(build_sfb_rdp_config(), client_addr);
        let mut rx_buf: Vec<u8> = Vec::with_capacity(64 * 1024);
        let mut write_buf = WriteBuf::new();

        info!("Starting IronRDP connection sequence over SfB x-data stream");

        // Phase 1: RDP Connection Sequence (X.224 -> MCS -> Capabilities)
        while !connector.state().is_terminal() {
            if connector.should_perform_security_upgrade() {
                debug!("Bypassing TLS security upgrade for SfB SRTP-encrypted RDP");
                connector.mark_security_upgrade_as_done();
                continue;
            }

            let written = if let Some(hint) = connector.next_pdu_hint() {
                let pdu_size = loop {
                    match hint.find_size(&rx_buf) {
                        Ok(Some((_matched, size))) if rx_buf.len() >= size => break size,
                        Ok(Some(_)) | Ok(None) => match xdata_rx.recv().await {
                            Some(chunk) => {
                                if rx_buf.len() + chunk.len() > 16 * 1024 * 1024 {
                                    warn!(
                                        "Oversized x-data buffer (>16 MiB) during RDP handshake; aborting"
                                    );
                                    return;
                                }
                                rx_buf.extend_from_slice(&chunk);
                            }
                            None => {
                                warn!("x-data stream closed during RDP handshake");
                                return;
                            }
                        },
                        Err(e) => {
                            warn!(error = %e, "IronRDP PDU hint framing error during handshake");
                            return;
                        }
                    }
                };
                let frame: Vec<u8> = rx_buf.drain(..pdu_size).collect();
                match connector.step(&frame, None, &mut write_buf) {
                    Ok(w) => w,
                    Err(e) => {
                        warn!(error = %e, state = connector.state().name(), "IronRDP handshake step failed");
                        return;
                    }
                }
            } else {
                match connector.step_no_input(&mut write_buf) {
                    Ok(w) => w,
                    Err(e) => {
                        warn!(error = %e, state = connector.state().name(), "IronRDP handshake step_no_input failed");
                        return;
                    }
                }
            };

            if let Written::Size(_) = written {
                let out = write_buf.filled().to_vec();
                write_buf.clear();
                if xdata_tx.send(out).await.is_err() {
                    warn!("x-data tx closed during RDP handshake");
                    return;
                }
            }
        }

        let conn_res = match connector.state {
            ClientConnectorState::Connected { result } => result,
            other => {
                warn!(state = ?other, "IronRDP connector terminated without Connected state");
                return;
            }
        };

        info!(
            width = conn_res.desktop_size.width,
            height = conn_res.desktop_size.height,
            share_id = conn_res.share_id,
            "IronRDP session CONNECTED — receiving live screen share!"
        );

        let io_channel_id = conn_res.io_channel_id;
        let user_channel_id = conn_res.user_channel_id;
        let activation_factory = conn_res.activation_factory;

        // Phase 2: Active Session (Fast-Path & Slow-Path graphics -> RGBA32 framebuffer)
        if !is_valid_rdp_desktop_size(conn_res.desktop_size.width, conn_res.desktop_size.height) {
            warn!(
                width = conn_res.desktop_size.width,
                height = conn_res.desktop_size.height,
                "Rejecting oversized/invalid RDP desktop dimensions to prevent OOM"
            );
            return;
        }
        let mut image = DecodedImage::new(
            PixelFormat::RgbA32,
            conn_res.desktop_size.width,
            conn_res.desktop_size.height,
        );
        let mut active_stage = ActiveStageBuilder {
            static_channels: conn_res.static_channels,
            user_channel_id,
            io_channel_id,
            message_channel_id: conn_res.message_channel_id,
            share_id: conn_res.share_id,
            compression_type: conn_res.compression_type,
            enable_server_pointer: false,
            pointer_software_rendering: false,
        }
        .build();
        active_stage.set_drawing_orders(
            conn_res
                .drawing_orders_color_depth
                .map(|color_depth| DrawingOrdersConfig { color_depth }),
        );

        let mut frame_count: u64 = 0;

        loop {
            // Coalesce any already-queued x-data chunks before decoding so a multi-PDU frame
            // triggers only one 8.3 MB RGBA snapshot instead of one per TCP chunk.
            while let Ok(chunk) = xdata_rx.try_recv() {
                if rx_buf.len().saturating_add(chunk.len()) > MAX_RDP_RX_BUF_BYTES {
                    warn!(
                        "Oversized x-data buffer (>16 MiB) during active RDP session; terminating viewer"
                    );
                    return;
                }
                rx_buf.extend_from_slice(&chunk);
            }

            // Drain all complete PDUs currently in rx_buf using a read cursor (single compaction).
            let mut got_graphics = false;
            let mut rx_pos = 0usize;
            loop {
                let remaining = &rx_buf[rx_pos..];
                match ironrdp::pdu::find_size(remaining) {
                    Ok(Some(info)) if remaining.len() >= info.length => {
                        let pdu_slice = &remaining[..info.length];

                        // SfB Application Sharing MCU sends an unsolicited Server Demand Active PDU
                        // (without a preceding Deactivate All PDU) to switch to the presenter's
                        // actual desktop resolution. Handle it via ConnectionActivationSequence!
                        if info.action == Action::X224 && is_server_demand_active(pdu_slice) {
                            let pdu = pdu_slice.to_vec();
                            rx_pos += info.length;
                            rx_buf.drain(..rx_pos);
                            rx_pos = 0;
                            info!(
                                "Received unsolicited Server Demand Active PDU (SfB presenter switch) — reactivating!"
                            );
                            let mut react = activation_factory.create();
                            let mut first_input = Some(pdu);
                            while !react.state().is_terminal() {
                                let written = if let Some(initial) = first_input.take() {
                                    match react.step(&initial, None, &mut write_buf) {
                                        Ok(w) => w,
                                        Err(e) => {
                                            warn!(error = ?e, "IronRDP reactivation initial step failed");
                                            return;
                                        }
                                    }
                                } else if let Some(hint) = react.next_pdu_hint() {
                                    let pdu_size = loop {
                                        match hint.find_size(&rx_buf) {
                                            Ok(Some((_, size))) if rx_buf.len() >= size => {
                                                break size;
                                            }
                                            Ok(_) => match xdata_rx.recv().await {
                                                Some(chunk) => {
                                                    if rx_buf.len().saturating_add(chunk.len())
                                                        > MAX_RDP_RX_BUF_BYTES
                                                    {
                                                        warn!(
                                                            "Oversized x-data buffer (>16 MiB) during RDP reactivation; terminating viewer"
                                                        );
                                                        return;
                                                    }
                                                    rx_buf.extend_from_slice(&chunk);
                                                }
                                                None => return,
                                            },
                                            Err(e) => {
                                                warn!(error = ?e, "IronRDP reactivation framing error");
                                                return;
                                            }
                                        }
                                    };
                                    let next_pdu: Vec<u8> = rx_buf.drain(..pdu_size).collect();
                                    match react.step(&next_pdu, None, &mut write_buf) {
                                        Ok(w) => w,
                                        Err(e) => {
                                            warn!(error = ?e, "IronRDP reactivation step failed");
                                            return;
                                        }
                                    }
                                } else {
                                    match react.step_no_input(&mut write_buf) {
                                        Ok(w) => w,
                                        Err(e) => {
                                            warn!(error = ?e, "IronRDP reactivation step_no_input failed");
                                            return;
                                        }
                                    }
                                };
                                if let Written::Size(_) = written {
                                    let out = write_buf.filled().to_vec();
                                    write_buf.clear();
                                    if xdata_tx.send(out).await.is_err() {
                                        return;
                                    }
                                }
                            }
                            if let Some(ConnectionActivationState::Finalized {
                                desktop_size,
                                share_id,
                                static_channel_chunk_size,
                                drawing_orders_color_depth,
                                ..
                            }) = ironrdp::connector::state_downcast::<ConnectionActivationState>(
                                react.state(),
                            ) {
                                let desktop_size = *desktop_size;
                                let share_id = *share_id;
                                let static_channel_chunk_size = *static_channel_chunk_size;
                                let drawing_orders_color_depth = *drawing_orders_color_depth;
                                info!(
                                    width = desktop_size.width,
                                    height = desktop_size.height,
                                    share_id,
                                    "IronRDP REACTIVATED for presenter desktop!"
                                );
                                if !is_valid_rdp_desktop_size(
                                    desktop_size.width,
                                    desktop_size.height,
                                ) {
                                    warn!(
                                        width = desktop_size.width,
                                        height = desktop_size.height,
                                        "Rejecting oversized/invalid RDP desktop dimensions on reactivation"
                                    );
                                    return;
                                }
                                image = DecodedImage::new(
                                    PixelFormat::RgbA32,
                                    desktop_size.width,
                                    desktop_size.height,
                                );
                                active_stage.reactivate(
                                    io_channel_id,
                                    user_channel_id,
                                    share_id,
                                    false,
                                    false,
                                    static_channel_chunk_size,
                                );
                                active_stage.set_drawing_orders(
                                    drawing_orders_color_depth
                                        .map(|color_depth| DrawingOrdersConfig { color_depth }),
                                );
                            }
                            continue;
                        }

                        let pdu_len = info.length;
                        let process_res =
                            active_stage.process(&mut image, info.action, pdu_slice, None);
                        let err_head_hex = if process_res.is_err() {
                            Some(
                                pdu_slice
                                    .iter()
                                    .take(32)
                                    .map(|b| format!("{b:02x}"))
                                    .collect::<Vec<_>>()
                                    .join(" "),
                            )
                        } else {
                            None
                        };
                        rx_pos += pdu_len;

                        match process_res {
                            Ok(outputs) => {
                                for out in outputs {
                                    match out {
                                        ActiveStageOutput::ResponseFrame(bytes) => {
                                            if xdata_tx.send(bytes).await.is_err() {
                                                return;
                                            }
                                        }
                                        ActiveStageOutput::GraphicsUpdate(rect) => {
                                            debug!(?rect, pdu_len, "Viewer GraphicsUpdate");
                                            got_graphics = true;
                                        }
                                        ActiveStageOutput::Terminate(reason) => {
                                            info!(?reason, "RDP screen share terminated by server");
                                            return;
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            Err(e) => {
                                warn!(
                                    error = ?e,
                                    action = ?info.action,
                                    pdu_len,
                                    head_hex = %err_head_hex.unwrap_or_default(),
                                    "IronRDP ActiveStage process error (continuing)"
                                );
                            }
                        }
                    }
                    Ok(_) => break,
                    Err(e) => {
                        warn!(error = %e, "IronRDP framing error in ActiveStage");
                        return;
                    }
                }
            }

            if rx_pos > 0 {
                if rx_pos >= rx_buf.len() {
                    rx_buf.clear();
                    if rx_buf.capacity() > 256 * 1024 {
                        rx_buf.shrink_to(64 * 1024);
                    }
                } else {
                    rx_buf.drain(..rx_pos);
                }
            }

            if got_graphics {
                frame_count += 1;
                if frame_count == 1 || frame_count.is_multiple_of(30) {
                    info!(
                        frames = frame_count,
                        width = image.width(),
                        height = image.height(),
                        "Decoded RDP screen-share frame"
                    );
                }
                // Check channel capacity BEFORE allocating the 8.3 MB framebuffer copy.
                if let Ok(permit) = frame_tx.try_reserve() {
                    permit.send(RdpFrame {
                        width: image.width() as u32,
                        height: image.height() as u32,
                        rgba: image.data().to_vec(),
                    });
                }
            }

            match xdata_rx.recv().await {
                Some(chunk) => {
                    if rx_buf.len().saturating_add(chunk.len()) > MAX_RDP_RX_BUF_BYTES {
                        warn!(
                            "Oversized x-data buffer (>16 MiB) during active RDP receive; terminating viewer"
                        );
                        return;
                    }
                    rx_buf.extend_from_slice(&chunk);
                }
                None => {
                    info!("x-data stream closed, stopping RDP viewer");
                    break;
                }
            }
        }
    });

    (frame_rx, handle)
}

fn is_server_demand_active(pdu: &[u8]) -> bool {
    let Ok(sdi) = ironrdp::pdu::mcs::decode_send_data_indication(pdu) else {
        return false;
    };
    let Ok(sc) = ironrdp::pdu::rdp::headers::decode_share_control(sdi) else {
        return false;
    };
    matches!(sc.pdu, ShareControlPdu::ServerDemandActive(_))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_sfb_rdp_config_with_standard_security_only() {
        let cfg = build_sfb_rdp_config();
        assert!(!cfg.enable_tls);
        assert!(!cfg.enable_credssp);
        assert!(cfg.enable_standard_rdp_security);
        assert_eq!(cfg.desktop_size.width, 1280);
        assert_eq!(cfg.desktop_size.height, 720);
    }
}
