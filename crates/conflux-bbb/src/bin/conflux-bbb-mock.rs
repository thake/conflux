use clap::Parser;
use conflux_bbb::{start_bbb_mock_server, BbbMockConfig};
use std::net::SocketAddr;
use std::time::Duration;
use tracing::info;

#[derive(Parser)]
#[command(
    name = "conflux-bbb-mock",
    about = "Local BigBlueButton 3.0+ GraphQL-over-WebSocket & WebRTC SFU mock server"
)]
struct Args {
    /// Address to bind to
    #[arg(long, default_value = "127.0.0.1:8090")]
    bind: SocketAddr,

    /// Waiting-room admission delay in milliseconds
    #[arg(long, default_value_t = 600)]
    lobby_delay_ms: u64,

    /// Simulate moderator denying waiting-room admission
    #[arg(long, default_value_t = false)]
    deny_lobby: bool,

    /// Join user as a viewer instead of moderator (hides moderator breakout controls)
    #[arg(long, default_value_t = false)]
    viewer_only: bool,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    let args = Args::parse();
    let server = start_bbb_mock_server(
        args.bind,
        BbbMockConfig {
            lobby_delay: Duration::from_millis(args.lobby_delay_ms),
            deny_lobby: args.deny_lobby,
            moderator: !args.viewer_only,
            include_initial_slide: true,
        },
    )
    .await?;

    let url = server.greenlight_url();
    info!("Mock BigBlueButton 3.0+ server listening on {}", server.base_url);
    info!("Greenlight URL: {}", url);
    info!("Connect with:   conflux {}", url);
    tokio::signal::ctrl_c().await?;
    server.shutdown();
    Ok(())
}
