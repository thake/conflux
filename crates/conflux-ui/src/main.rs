use gtk4::Application;
use gtk4::prelude::*;
use std::sync::Arc;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        #[cfg(any(debug_assertions, feature = "test-harness"))]
        let extra_opts = "\n  \
               --snapshot-dir <DIR>       Capture headless UI snapshots into <DIR>\n  \
               --ux-filter <PATTERN>      Filter cases in --ux-regression-test (e.g. R22.3)";
        #[cfg(not(any(debug_assertions, feature = "test-harness")))]
        let extra_opts = "";
        println!(
            "Conflux {} — Native multi-protocol video conferencing client\n\n\
             Usage: conflux [OPTIONS] [MEETING_URL]\n\n\
             Supported protocols:\n  \
               - Skype for Business Server 2019 (https://..., lync15://..., sfb://...)\n  \
               - BigBlueButton 3.0 / 4.0 (Greenlight & sessionToken URLs, LiveKit & SFU)\n  \
               - LiveKit Meet (livekit://..., wss://.../rtc?access_token=..., https://meet.livekit.io/...)\n  \
               - Jitsi Meet (https://meet.jit.si/<room>, jitsi://<host>/<room>)\n  \
               - MatrixRTC / Element Call (https://call.element.io/<room>, matrix://<host>/<room>)\n  \
               - Cisco Meeting Server Web Bridge 3 (https://.../invited.sf?id=...&secret=..., https://.../en-US/meeting/<id>?passcode=...)\n\n\
             Options:\n  \
               -h, --help                 Show this help message and exit\n  \
               -V, --version              Show version and exit\n  \
               --no-hw-accel              Disable GPU hardware video acceleration (CPU only){}",
            env!("CARGO_PKG_VERSION"),
            extra_opts,
        );
        return Ok(());
    }
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("conflux {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,zbus::proxy=error".into()),
        )
        .init();

    let cli_no_hw = args.iter().any(|a| a == "--no-hw-accel");
    let hw_accel_saved = conflux_ui::saved_hardware_acceleration_enabled();
    if cli_no_hw {
        conflux_media::force_disable_hw_accel();
    } else if !hw_accel_saved {
        conflux_media::set_hw_accel_enabled(false);
    }
    // Honor `--no-hw-accel` (and saved `hardware_acceleration = false`) for GTK4 GSK rendering
    // too so older Intel/Nouveau/broken-Vulkan GPUs and VMs fall back cleanly to Cairo unless
    // the user explicitly configured `GSK_RENDERER`.
    if std::env::var_os("GSK_RENDERER").is_none() && !conflux_media::is_hw_accel_enabled() {
        // SAFETY: Called once at process startup before spawning any worker threads or initializing GTK.
        unsafe {
            std::env::set_var("GSK_RENDERER", "cairo");
        }
    }

    conflux_media::init()?;
    // Warm GPU hardware codec capabilities on a background thread ONLY when HW acceleration is
    // enabled so `--no-hw-accel` and persisted `hardware_acceleration = false` never touch GPU drivers.
    if conflux_media::is_hw_accel_enabled() {
        std::thread::spawn(|| {
            let _ = conflux_media::hwaccel::probe_capabilities();
        });
    }

    // Scale Tokio worker threads to host CPU count (clamped 2..=6, overridable via
    // `CONFLUX_TOKIO_WORKERS`) so 2-core laptops are not oversubscribed and 16+ core workstations
    // don't spawn unnecessary idle async workers.
    let default_workers = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 6))
        .unwrap_or(2);
    let worker_threads = std::env::var("CONFLUX_TOKIO_WORKERS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n >= 1)
        .unwrap_or(default_workers);
    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(worker_threads)
            .enable_all()
            .build()?,
    );
    let rt_for_activate = Arc::clone(&rt);

    #[cfg(any(debug_assertions, feature = "test-harness"))]
    let (
        self_test,
        media_e2e_test,
        bbb_e2e_test,
        memory_safety_test,
        ux_regression_test,
        snapshot_dir,
    ) = {
        let self_test = args.iter().any(|a| a == "--self-test");
        let media_e2e_test = args.iter().any(|a| a == "--media-e2e-test");
        let bbb_e2e_test = args.iter().any(|a| a == "--bbb-e2e-test");
        let memory_safety_test = args.iter().any(|a| a == "--memory-safety-test");
        let ux_regression_test = args.iter().any(|a| a == "--ux-regression-test");
        let snapshot_dir = args
            .windows(2)
            .find(|w| w[0] == "--snapshot-dir")
            .map(|w| std::path::PathBuf::from(&w[1]));
        if let Some(filter) = args
            .windows(2)
            .find(|w| w[0] == "--ux-filter")
            .map(|w| w[1].clone())
            && !filter.trim().is_empty()
        {
            conflux_ui::set_ux_filter(Some(filter.trim().to_string()));
        }
        (
            self_test,
            media_e2e_test,
            bbb_e2e_test,
            memory_safety_test,
            ux_regression_test,
            snapshot_dir,
        )
    };
    #[cfg(not(any(debug_assertions, feature = "test-harness")))]
    let (
        self_test,
        media_e2e_test,
        bbb_e2e_test,
        memory_safety_test,
        ux_regression_test,
        snapshot_dir,
    ): (bool, bool, bool, bool, bool, Option<std::path::PathBuf>) =
        (false, false, false, false, false, None);

    let mut initial_url = None;
    let mut skip_next = false;
    let mut after_double_dash = false;
    for a in &args {
        if after_double_dash {
            initial_url = Some(a.clone());
            break;
        }
        if skip_next {
            skip_next = false;
            continue;
        }
        if a == "--" {
            after_double_dash = true;
            continue;
        }
        #[cfg(any(debug_assertions, feature = "test-harness"))]
        if a == "--snapshot-dir" || a == "--ux-filter" {
            skip_next = true;
            continue;
        }
        if !a.starts_with('-') {
            initial_url = Some(a.clone());
            break;
        }
    }

    let is_test_mode = self_test
        || media_e2e_test
        || bbb_e2e_test
        || memory_safety_test
        || ux_regression_test
        || snapshot_dir.is_some();
    let mut app_builder = Application::builder().application_id("org.thake.Conflux");
    if is_test_mode {
        app_builder = app_builder.flags(gtk4::gio::ApplicationFlags::NON_UNIQUE);
    } else {
        app_builder = app_builder.flags(gtk4::gio::ApplicationFlags::HANDLES_COMMAND_LINE);
    }
    let gtk_app = app_builder.build();

    if !is_test_mode {
        let rt_for_cl = Arc::clone(&rt_for_activate);
        gtk_app.connect_command_line(move |application, cmdline| {
            let cli_args: Vec<String> = cmdline
                .arguments()
                .into_iter()
                .skip(1)
                .filter_map(|os| os.into_string().ok())
                .collect();
            let mut url_arg: Option<String> = None;
            let mut after_dd = false;
            for a in &cli_args {
                if after_dd {
                    url_arg = Some(a.clone());
                    break;
                }
                if a == "--" {
                    after_dd = true;
                    continue;
                }
                if !a.starts_with('-') {
                    url_arg = Some(a.clone());
                    break;
                }
            }
            if let Some(win) = application.active_window() {
                if let Some(url) = url_arg {
                    application.activate_action("open-url", Some(&url.to_variant()));
                }
                win.present();
            } else {
                conflux_ui::app::build_ui(
                    application,
                    Arc::clone(&rt_for_cl),
                    url_arg,
                    false,
                    false,
                    false,
                    false,
                    None,
                );
            }
            0
        });
    }

    gtk_app.connect_activate(move |application| {
        #[cfg(any(debug_assertions, feature = "test-harness"))]
        if memory_safety_test {
            conflux_ui::memory_safety_tests::run_gtk4_memory_safety_suite(application);
            application.quit();
            return;
        }
        if !self_test
            && !media_e2e_test
            && !bbb_e2e_test
            && !ux_regression_test
            && snapshot_dir.is_none()
            && let Some(win) = application.active_window()
        {
            win.present();
            return;
        }
        conflux_ui::app::build_ui(
            application,
            Arc::clone(&rt_for_activate),
            initial_url.clone(),
            self_test,
            media_e2e_test,
            bbb_e2e_test,
            ux_regression_test,
            snapshot_dir.clone(),
        );
    });

    if is_test_mode {
        gtk_app.run_with_args::<&str>(&[]);
    } else {
        // Forward CLI args through GTK single-instance command-line handling so clicking
        // `sfb://`, `lync15://`, `livekit://`, `jitsi://`, `matrix://`, or `cms://` links
        // while Conflux is already open routes the URL to the active window!
        gtk_app.run();
    }
    drop(gtk_app);
    // Bound Tokio blocking-pool shutdown so a slow PipeWire/GStreamer teardown on window close
    // can never leave the process hanging after the main window exits.
    if let Ok(runtime) = Arc::try_unwrap(rt) {
        runtime.shutdown_timeout(std::time::Duration::from_secs(2));
    }
    Ok(())
}
