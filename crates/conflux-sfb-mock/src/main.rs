use clap::Parser;
use conflux_sfb_mock::{start_mock_server, MockServerConfig};
use std::net::SocketAddr;
use std::time::Duration;
use tracing::info;

#[derive(Parser)]
#[command(name = "conflux-sfb-mock", about = "Local Skype for Business Server 2019 mock")]
struct Args {
    /// Address to bind to
    #[arg(long, default_value = "127.0.0.1:8443")]
    bind: SocketAddr,

    /// Delay in milliseconds before automatically admitting a guest from the lobby
    #[arg(long, default_value_t = 1200)]
    lobby_delay_ms: u64,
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
    let server = start_mock_server(
        args.bind,
        MockServerConfig {
            lobby_admit_delay: Duration::from_millis(args.lobby_delay_ms),
            ..Default::default()
        },
    )
    .await?;

    info!("Mock SfB Server 2019 listening on {}", server.base_url);
    info!("Sample meeting URL: {}", server.sample_meeting_url());
    tokio::signal::ctrl_c().await?;
    server.shutdown();
    Ok(())
}
