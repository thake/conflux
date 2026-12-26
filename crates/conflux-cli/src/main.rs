mod join;
mod probe;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "conflux-cli",
    about = "CLI client & protocol inspector for Skype for Business meetings on Linux"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Read-only probe of a meet. URL to inspect SfB server version and Join Launcher metadata
    Probe {
        /// Meeting URL (e.g. `<https://meet.example.com/user/MEETINGID>`)
        url: String,
    },
    /// Fetch live MRAS TURN credentials and allocate an Edge relay port via [MS-TURN] Pseudo-TLS 443
    TurnProbe {
        /// Meeting URL
        url: String,
    },
    /// Join a meeting and test live RDP applicationSharing (ICE-TCP + SRTP x-data PT=127)
    AppshareProbe {
        /// Meeting URL
        url: String,
        /// Guest display name
        #[arg(short, long, default_value = "Lukas Becker")]
        name: String,
        /// Share a synthetic 1280x720 SMPTE screen via IronRDP server (sharer role) instead of viewing
        #[arg(long)]
        share: bool,
        /// Optional output directory to save decoded RDP frames #1 and #5 as PPM files
        #[arg(long)]
        dump_dir: Option<std::path::PathBuf>,
    },
    /// Join a meeting anonymously as a guest (lobby + chat + live ICE/SRTP audio)
    Join {
        /// Meeting URL
        url: String,
        /// Guest display name
        #[arg(short, long, default_value = "Alex Weber")]
        name: String,
        /// Automatically send addAudioVideo SDES-SRTP offer once admitted from the lobby
        #[arg(long)]
        auto_av: bool,
        /// Send a synthetic GStreamer test tone (440Hz G.722) instead of microphone input
        #[arg(long)]
        test_audio: bool,
        /// Also negotiate H.264 video (`m=video`) and stream test video over SDES-SRTP
        #[arg(long)]
        video: bool,
        /// Mark the video stream as VbSS screen sharing (`a=content:applicationsharing`)
        #[arg(long)]
        vbss: bool,
        /// GStreamer videotestsrc pattern to send (e.g. ball, smpte, red, green, blue)
        #[arg(long, default_value = "ball")]
        video_pattern: String,
        /// Negotiate video + send RTCP VSR to receive remote video without sending local test video
        #[arg(long)]
        video_rx_only: bool,
        /// Use MultiStreamVideoReceiver + per-slot VSR to verify simultaneous multi-participant Gallery View
        #[arg(long)]
        gallery: bool,
        /// Save the 5th decoded inbound video frame as a PPM image and log its RGB stats
        #[arg(long)]
        dump_frame: Option<String>,
    },
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .init();

    let cli = Cli::parse();

    match cli.command {
        Commands::Probe { url } => probe::run_probe(url).await?,
        Commands::TurnProbe { url } => probe::run_turn_probe(url).await?,
        Commands::Join {
            url,
            name,
            auto_av,
            test_audio,
            video,
            vbss,
            video_pattern,
            video_rx_only,
            gallery,
            dump_frame,
        } => {
            join::run_join(
                url,
                name,
                auto_av,
                test_audio,
                video,
                vbss,
                video_pattern,
                video_rx_only,
                gallery,
                dump_frame,
            )
            .await?;
        }
        Commands::AppshareProbe {
            url,
            name,
            share,
            dump_dir,
        } => {
            probe::run_appshare_probe(url, name, share, dump_dir).await?;
        }
    }

    Ok(())
}
