//! Cross-Protocol Technical Problems, Fault Resilience, and Capability Gap Tests
//!
//! Exercises fault handling & protocol capabilities across SfB, BBB 3.0 (SFU), BBB 4.0 (LiveKit),
//! Standalone LiveKit, and `conflux-media::webrtc`:
//!   1. Unreachable server / connection refused across all 4 protocols
//!   2. Malformed URLs & missing LiveKit token rejection
//!   3. BBB 4.0 Waiting Room / Lobby Denial (`ConferenceState::Denied`)
//!   4. BBB 3.0 SFU audio failure -> graceful degradation to video/screenshare-only bridge
//!   5. BBB 3.0 server-initiated screen share interruption (`stopSharing`) & recovery
//!   6. LiveKit server-initiated kick (`LeaveRequest`) stops cleanly without infinite reconnect
//!   7. WebRTC non-`sha-256` DTLS fingerprints (`sha-1`, `sha-224`, `sha-384`, `sha-512`) & malformed SDP rejection
//!   8. Rapid idempotent media toggles & double `leave()` across BBB 3.0, BBB 4.0, and LiveKit
//!   9. Standalone LiveKit capabilities: cam toggle, screen share ON/OFF + cam restore, multi-participant roster
//!  10. HTTP 500 / 401 server fault handling across SfB & BBB
//!  11. Duplicate participant deduplication in BBB roster

use conflux_bbb::backend::BbbBackend;
use conflux_bbb::{BbbMockConfig, BbbMockServerMode, start_bbb_mock_server};
use conflux_cli::default_registry;
use conflux_cms::backend::CmsBackend;
use conflux_cms::{MockCmsConfig, MockCmsServer};
use conflux_core::{
    ConferenceEvent, ConferenceState, CoreError, MeetingBackend, WebRtcMediaCommand,
};
use conflux_livekit::backend::LiveKitBackend;
use conflux_livekit::{LiveKitClient, LiveKitEvent, LiveKitMockConfig, start_livekit_mock_server};
use conflux_media::webrtc::WebRtcPeer;
use conflux_sfb::backend::SfbBackend;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn closed_localhost_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().unwrap().port()
}

/// Spawns a minimal TCP server that replies to every HTTP request with the given status line.
async fn spawn_http_error_server(
    status_line: &'static str,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fault server");
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Length: 12\r\nConnection: close\r\n\r\nserver fault"
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    (addr, handle)
}

async fn wait_media_ready(rx: &mut tokio::sync::broadcast::Receiver<ConferenceEvent>) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Ok(ev) = rx.recv().await {
            if matches!(
                ev,
                ConferenceEvent::ServerInfo {
                    media_ready: true,
                    ..
                }
            ) {
                return;
            }
        }
        panic!("event stream ended before ServerInfo(media_ready=true)");
    })
    .await
    .expect("timed out waiting for ServerInfo(media_ready=true)");
}

async fn wait_connected(rx: &mut tokio::sync::broadcast::Receiver<ConferenceEvent>) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Ok(ev) = rx.recv().await {
            if matches!(
                ev,
                ConferenceEvent::StateChanged(ConferenceState::Connected)
            ) {
                return;
            }
        }
        panic!("event stream ended before Connected");
    })
    .await
    .expect("timed out waiting for Connected");
}

mod bbb_livekit;
mod cms;
mod jitsi_matrix;
mod turn_codecs;
