#[path = "../common/mod.rs"]
mod common;

use conflux_core::{activate_av_bridges, start_av_negotiation};
use conflux_media::build_rtcp_receiver_report;
use conflux_sfb::{
    MeetingClient, MeetingEvent, MeetingState, SrtpKeyMaterial, accept_appsharing_xdata,
    parse_sdp_answer,
};
use conflux_sfb_media::{
    RdpFrame, SrtpAudioTransport, SrtpEndpointConfig, SrtpVideoReceiver, SrtpVideoSender,
    spawn_rdp_sharer,
};
use conflux_sfb_mock::{MockServerConfig, start_mock_server};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{Mutex, Notify};

/// Tier 1 headless in-process GTK4 UI E2E test:
/// Spins up a real local `conflux-sfb-mock` server and drives the full `conflux` GTK4 UI
/// headlessly through:
///   Settings dialog (open, Audio & Video ↔ Background tabs, Blur/Office/Off effects, close)
///   → Pre-Join probe → Join Meeting → Lobby → Active Meeting
///   → All 5 layouts (Speaker, Top Strip, Side-by-Side, Focus, Gallery)
///   → Sidebar hide/show & People/Chat tabs
///   → Send Chat message & verify rendered row
///   → Clean Leave back to Pre-Join.
mod bbb_livekit;
mod protocols_ux;
mod sfb_media;
