mod bots;
mod ivf;
mod ivf_io;
#[cfg(feature = "protocol-sfb")]
mod join;
#[cfg(feature = "protocol-sfb")]
mod probe;

use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "conflux-cli",
    about = "Headless CLI client, protocol inspector & multi-protocol video-loop bot runner for Conflux"
)]
struct Cli {
    /// Disable GPU hardware video acceleration (CPU only)
    #[arg(long, global = true)]
    no_hw_accel: bool,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Read-only probe of any supported Conflux meeting URL to inspect protocol & server metadata
    Probe {
        /// Meeting URL (any compiled-in Conflux protocol)
        url: String,
    },
    /// Fetch live MRAS TURN credentials and allocate an Edge relay port via [MS-TURN] Pseudo-TLS 443
    #[cfg(feature = "protocol-sfb")]
    TurnProbe {
        /// Meeting URL
        url: String,
    },
    /// Join a meeting and test live RDP applicationSharing (ICE-TCP + SRTP x-data PT=127)
    #[cfg(feature = "protocol-sfb")]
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
    /// Join a Skype for Business meeting anonymously as a guest (lobby + chat + live ICE/SRTP audio)
    #[cfg(feature = "protocol-sfb")]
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
    /// Generate distinct procedural multi-resolution VP8 IVF loop clips (via ffmpeg) for lightweight `bots` demos
    GenerateClips {
        /// Output directory where `clip_{i}_{w}x{h}.ivf` ladders will be written
        out_dir: PathBuf,
        /// Number of distinct visual clips to generate
        #[arg(long, default_value_t = 5)]
        count: usize,
        /// Duration of each loop clip in seconds
        #[arg(long, default_value_t = 30)]
        duration: u32,
        /// Comma-separated resolution ladder (`WIDTHxHEIGHT`) rendered for every clip
        #[arg(
            long,
            value_delimiter = ',',
            default_values_t = vec!["320x180".to_string(), "640x360".to_string(), "1280x720".to_string()]
        )]
        resolutions: Vec<String>,
        /// Clip frame rate (also sets keyframe interval to 1s)
        #[arg(long, default_value_t = 30)]
        fps: u32,
    },
    /// Launch lightweight headless participants looping pre-encoded VP8 IVF ladders on ANY Conflux protocol
    /// (BigBlueButton 3.0/4.0, Jitsi Meet, LiveKit, MatrixRTC, Cisco Meeting Server)
    Bots {
        /// Shared meeting URL joined by all `--count` bots (e.g. Jitsi, LiveKit, MatrixRTC, CMS, BBB demo)
        #[arg(long)]
        url: Option<String>,
        /// Number of bots to spawn when using `--url` (ignored if `--names` is provided)
        #[arg(short = 'n', long, default_value_t = 5)]
        count: usize,
        /// Optional comma-separated display names when using `--url`
        #[arg(long, value_delimiter = ',')]
        names: Vec<String>,
        /// Explicit per-bot `Display Name=URL` entry (repeatable; useful for signed BBB/LiveKit URLs)
        #[arg(long = "participant")]
        participants: Vec<String>,
        /// File containing `Display Name=URL` lines (`#` comments allowed; `-` reads from stdin)
        #[arg(long)]
        participants_file: Option<PathBuf>,
        /// Directory containing `.ivf` VP8 loop clips (multi-resolution files auto-group into ladders)
        #[arg(long)]
        clips_dir: Option<PathBuf>,
        /// Explicit `.ivf` VP8 clip file(s) to loop (repeatable)
        #[arg(long = "clip")]
        clips: Vec<PathBuf>,
        /// Automatically generate procedural VP8 IVF ladders into `--clips-dir` if none exist yet
        #[arg(long)]
        auto_generate_clips: bool,
        /// Number of distinct visual clips to generate when `--auto-generate-clips` triggers
        #[arg(long, default_value_t = 5)]
        generate_count: usize,
        /// Duration in seconds per clip when `--auto-generate-clips` triggers
        #[arg(long, default_value_t = 30)]
        generate_duration: u32,
        /// Comma-separated resolution ladder generated when `--auto-generate-clips` triggers
        #[arg(
            long,
            value_delimiter = ',',
            default_values_t = vec!["320x180".to_string(), "640x360".to_string(), "1280x720".to_string()]
        )]
        generate_resolutions: Vec<String>,
        /// Frame rate used when `--auto-generate-clips` triggers
        #[arg(long, default_value_t = 30)]
        generate_fps: u32,
        /// Optional maximum video height ceiling for single-stream protocols (0 = auto/highest allowed)
        #[arg(long, default_value_t = 0)]
        max_height: u32,
        /// Concurrent join batch size (prevents signaling/SFU thundering herd)
        #[arg(long, default_value_t = 6)]
        batch_size: usize,
        /// Per-bot join timeout in seconds
        #[arg(long, default_value_t = 20)]
        join_timeout: u64,
        /// Join with microphone unmuted (defaults to muted silent video bots)
        #[arg(long)]
        unmuted: bool,
    },
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let default_workers = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 8))
        .unwrap_or(2);
    let worker_threads = std::env::var("CONFLUX_TOKIO_WORKERS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n >= 1)
        .unwrap_or(default_workers);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(worker_threads)
        .enable_all()
        .build()?;
    rt.block_on(async_main())
}

async fn async_main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .init();

    let cli = Cli::parse();
    if cli.no_hw_accel {
        conflux_media::force_disable_hw_accel();
    }

    match cli.command {
        Commands::Probe { url } => run_unified_probe(url).await?,
        #[cfg(feature = "protocol-sfb")]
        Commands::TurnProbe { url } => probe::run_turn_probe(url).await?,
        #[cfg(feature = "protocol-sfb")]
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
        #[cfg(feature = "protocol-sfb")]
        Commands::AppshareProbe {
            url,
            name,
            share,
            dump_dir,
        } => {
            probe::run_appshare_probe(url, name, share, dump_dir).await?;
        }
        Commands::GenerateClips {
            out_dir,
            count,
            duration,
            resolutions,
            fps,
        } => {
            let parsed_res: Vec<(u32, u32)> = resolutions
                .iter()
                .map(|s| ivf::parse_resolution(s))
                .collect::<Result<Vec<_>, _>>()?;
            let paths = ivf_io::generate_demo_clips_async(
                out_dir.clone(),
                count,
                duration,
                parsed_res.clone(),
                fps,
            )
            .await?;
            println!(
                "Generated {} VP8 IVF clip(s) ({:?} @ {} fps, {}s) in {}:",
                paths.len(),
                parsed_res,
                fps,
                duration,
                out_dir.display()
            );
            for p in paths {
                println!("  - {}", p.display());
            }
        }
        Commands::Bots {
            url,
            count,
            names,
            participants,
            participants_file,
            clips_dir,
            clips,
            auto_generate_clips,
            generate_count,
            generate_duration,
            generate_resolutions,
            generate_fps,
            max_height,
            batch_size,
            join_timeout,
            unmuted,
        } => {
            bots::run_bots(bots::BotsConfig {
                url,
                count,
                names,
                participants,
                participants_file,
                clips_dir,
                clips,
                auto_generate_clips,
                generate_count,
                generate_duration_secs: generate_duration,
                generate_resolutions,
                generate_fps,
                max_height,
                batch_size,
                join_timeout_secs: join_timeout,
                unmuted,
            })
            .await?;
        }
    }

    Ok(())
}

async fn run_unified_probe(raw_url: String) -> Result<(), Box<dyn std::error::Error>> {
    let registry = conflux_cli::default_registry();
    let url = registry.normalize_url(&raw_url);
    let provider = registry.detect(&url).ok_or_else(|| {
        format!(
            "Unsupported meeting URL (compiled protocols: {})",
            registry
                .providers()
                .iter()
                .map(|p| p.protocol_id())
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;
    let backend = provider.create_backend()?;
    let report = backend.probe(&url).await?;
    println!("=== Meeting Probe Report ===");
    println!(
        "  Protocol:     {} ({})",
        report.protocol_name, report.protocol_id
    );
    println!("  Server Host:  {}", report.server_host);
    println!(
        "  URL:          {}",
        conflux_common::redact_url_secrets(&report.normalized_url)
    );
    println!("  Summary:      {}", report.summary);
    println!(
        "  Capabilities: audio={} video={} screenshare={} chat={} polls={} breakouts={} whiteboard={}",
        report.capabilities.audio,
        report.capabilities.video,
        report.capabilities.screenshare,
        report.capabilities.chat,
        report.capabilities.polls,
        report.capabilities.breakout_rooms,
        report.capabilities.presentation_view,
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parses_global_no_hw_accel_flag_before_and_after_subcommand() {
        let default_cli = Cli::try_parse_from(["conflux-cli", "probe", "https://example.org/room"])
            .expect("default probe parses");
        assert!(!default_cli.no_hw_accel);

        let before = Cli::try_parse_from([
            "conflux-cli",
            "--no-hw-accel",
            "probe",
            "https://example.org/room",
        ])
        .expect("--no-hw-accel before subcommand parses");
        assert!(before.no_hw_accel);

        let after = Cli::try_parse_from([
            "conflux-cli",
            "probe",
            "https://example.org/room",
            "--no-hw-accel",
        ])
        .expect("--no-hw-accel after subcommand parses");
        assert!(after.no_hw_accel);
    }
}
