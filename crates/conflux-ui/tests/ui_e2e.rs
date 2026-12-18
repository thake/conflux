mod common;

use conflux_sfb_mock::{start_mock_server, MockServerConfig};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

/// Tier 1 headless in-process GTK4 UI E2E test:
/// Spins up a real local `conflux-sfb-mock` server and drives the full `conflux` GTK4 UI
/// headlessly through:
///   Settings dialog (open, Audio & Video ↔ Background tabs, Blur/Office/Off effects, close)
///   → Pre-Join probe → Join Meeting → Lobby → Active Meeting
///   → All 5 layouts (Speaker, Top Strip, Side-by-Side, Focus, Gallery)
///   → Sidebar hide/show & People/Chat tabs
///   → Send Chat message & verify rendered row
///   → Clean Leave back to Pre-Join.
#[test]
fn headless_gtk4_ui_e2e_test_drive_against_mock_server() {
    let Some(headless) = common::HeadlessDisplay::start() else {
        eprintln!("Skipping headless UI E2E test: neither xvfb-run nor gnome-shell --headless is available");
        return;
    };

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let server = rt
        .block_on(start_mock_server(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            MockServerConfig {
                lobby_admit_delay: Duration::from_millis(200),
                server_fqdn: "mock-sfb2019.local".into(),
            },
        ))
        .expect("start mock SfB server");
    let meeting_url = server.sample_meeting_url();

    let bin = env!("CARGO_BIN_EXE_conflux");
    let output = headless
        .command(bin, &["--self-test", &meeting_url])
        .output()
        .expect("failed to launch conflux --self-test");

    server.shutdown();

    if !output.status.success() {
        panic!(
            "headless GTK4 UI E2E failed with {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}
