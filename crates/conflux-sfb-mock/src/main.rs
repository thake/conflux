use clap::Parser;
use conflux_sfb_mock::demo_bot::{
    prepare_demo_appsharing, spawn_demo_media_bot, spawn_demo_screenshare_bot, DemoBotConfig,
};
use conflux_sfb_mock::{start_mock_server, MockServerConfig};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tracing::info;

#[derive(Parser)]
#[command(
    name = "conflux-sfb-mock",
    about = "Local Skype for Business Server 2019 mock with built-in demo media & screen-share bot"
)]
struct Args {
    /// Address to bind to
    #[arg(long, default_value = "127.0.0.1:8443")]
    bind: SocketAddr,

    /// Delay in milliseconds before automatically admitting a guest from the lobby
    #[arg(long, default_value_t = 800)]
    lobby_delay_ms: u64,

    /// Number of simulated remote H.264 video streams (0 to disable demo media bot, 1..=9)
    #[arg(long, default_value_t = 3)]
    demo_participants: usize,

    /// Stream simulated G.722 SRTP audio from the demo media bot
    #[arg(long, default_value_t = false)]
    demo_audio: bool,

    /// Stream a live encrypted RDP screen share (640×360 animated slide) from the demo bot
    #[arg(long, default_value_t = false)]
    demo_screenshare: bool,

    /// Simulate the organizer denying lobby admission
    #[arg(long, default_value_t = false)]
    deny_lobby: bool,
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
    let media_bot_needed = args.demo_participants > 0 || args.demo_audio || args.demo_screenshare;
    if media_bot_needed {
        conflux_media::init()?;
    }

    let appsharing_setup = if args.demo_screenshare {
        Some(prepare_demo_appsharing().await?)
    } else {
        None
    };

    let server = Arc::new(
        start_mock_server(
            args.bind,
            MockServerConfig {
                lobby_admit_delay: Duration::from_millis(args.lobby_delay_ms),
                server_fqdn: "127.0.0.1".into(),
                appsharing_answer_href: appsharing_setup
                    .as_ref()
                    .map(|(_, _, _, href)| href.clone()),
                deny_lobby: args.deny_lobby,
                auto_reply_bot: true,
            },
        )
        .await?,
    );

    let meeting_url = server.sample_meeting_url();
    let mut bot_handles = Vec::new();

    if args.demo_participants > 0 || args.demo_audio {
        bot_handles.push(spawn_demo_media_bot(
            meeting_url.clone(),
            DemoBotConfig {
                video_streams: args.demo_participants.min(9),
                audio: args.demo_audio,
            },
        ));
    }
    if let Some((listener, server_key, ice_pwd, _)) = appsharing_setup {
        bot_handles.push(spawn_demo_screenshare_bot(
            Arc::clone(&server),
            listener,
            server_key,
            ice_pwd,
        ));
    }

    info!("Mock SfB Server 2019 listening on {}", server.base_url);
    info!("Sample meeting URL: {}", meeting_url);
    info!("Connect with: conflux {}", meeting_url);
    tokio::signal::ctrl_c().await?;

    for h in bot_handles {
        h.abort();
    }
    if let Ok(srv) = Arc::try_unwrap(server) {
        srv.shutdown();
    }
    Ok(())
}
