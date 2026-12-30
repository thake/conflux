#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static DISPLAY_SEQ: AtomicU64 = AtomicU64::new(1);

pub enum HeadlessBackend {
    /// Uses `xvfb-run -a` (headless X11, used in CI and systems with xvfb installed).
    Xvfb,
    /// Uses `gnome-shell --headless --virtual-monitor` (isolated headless Wayland compositor).
    GnomeHeadless {
        socket_name: String,
        compositor_bus_addr: Option<String>,
        child: Child,
    },
}

pub struct HeadlessDisplay {
    pub backend: HeadlessBackend,
    pub temp_config_dir: PathBuf,
}

impl HeadlessDisplay {
    /// Starts an isolated headless display server that NEVER renders to the user's live desktop.
    /// Returns `None` if neither `xvfb-run` nor `gnome-shell` is installed.
    pub fn start() -> Option<Self> {
        let seq = DISPLAY_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let temp_config_dir = std::env::temp_dir().join(format!("conflux-test-cfg-{pid}-{seq}"));
        let _ = std::fs::create_dir_all(&temp_config_dir);

        if command_exists("xvfb-run") {
            return Some(Self {
                backend: HeadlessBackend::Xvfb,
                temp_config_dir,
            });
        }

        if command_exists("gnome-shell") {
            let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")?;
            let socket_name = format!("wayland-conflux-test-{pid}-{seq}");
            let socket_path = Path::new(&runtime_dir).join(&socket_name);
            let _ = std::fs::remove_file(&socket_path);
            let bus_file = temp_config_dir.join("compositor.bus");
            let _ = std::fs::remove_file(&bus_file);

            let dbus_bin = find_dbus_run_session();
            let mut gs_cmd = if let Some(dbus) = dbus_bin {
                let mut c = Command::new(dbus);
                c.args([
                    "--",
                    "sh",
                    "-c",
                    "printf '%s' \"$DBUS_SESSION_BUS_ADDRESS\" > \"$1\"; exec gnome-shell --headless --virtual-monitor 1280x800 --wayland-display \"$2\"",
                    "conflux-headless-gs",
                    &bus_file.to_string_lossy(),
                    &socket_name,
                ]);
                c
            } else {
                let mut c = Command::new("gnome-shell");
                c.args([
                    "--headless",
                    "--virtual-monitor",
                    "1280x800",
                    "--wayland-display",
                    &socket_name,
                ]);
                c
            };
            #[cfg(unix)]
            gs_cmd.process_group(0);
            let child = gs_cmd
                .env_remove("DISPLAY")
                .env_remove("WAYLAND_DISPLAY")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok()?;

            let deadline = Instant::now() + Duration::from_secs(8);
            while Instant::now() < deadline {
                if socket_path.exists() {
                    let compositor_bus_addr = std::fs::read_to_string(&bus_file)
                        .ok()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                    return Some(Self {
                        backend: HeadlessBackend::GnomeHeadless {
                            socket_name,
                            compositor_bus_addr,
                            child,
                        },
                        temp_config_dir,
                    });
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }

        None
    }

    /// Builds a `Command` configured to run `program` strictly inside this headless display
    /// with an isolated `XDG_CONFIG_HOME` and isolated D-Bus session so real user settings
    /// and desktop notifications are untouched.
    pub fn command(&self, program: &str, args: &[&str]) -> Command {
        let already_dbus = program.ends_with("dbus-run-session");
        let mut cmd = match &self.backend {
            HeadlessBackend::Xvfb => {
                let mut c = Command::new("xvfb-run");
                c.arg("-a");
                if !already_dbus && let Some(dbus) = find_dbus_run_session() {
                    c.arg(dbus).arg("--");
                }
                c.arg(program).args(args);
                c.env_remove("WAYLAND_DISPLAY");
                c.env("GDK_BACKEND", "x11");
                c
            }
            HeadlessBackend::GnomeHeadless {
                socket_name,
                compositor_bus_addr,
                ..
            } => {
                let mut c = if !already_dbus && let Some(dbus) = find_dbus_run_session() {
                    let mut d = Command::new(dbus);
                    d.arg("--").arg(program).args(args);
                    d
                } else {
                    let mut p = Command::new(program);
                    p.args(args);
                    p
                };
                c.env_remove("DISPLAY");
                c.env("WAYLAND_DISPLAY", socket_name);
                c.env("GDK_BACKEND", "wayland");
                if let Some(bus_addr) = compositor_bus_addr {
                    c.env("CONFLUX_HEADLESS_COMPOSITOR_BUS", bus_addr);
                }
                c
            }
        };
        cmd.env("XDG_CONFIG_HOME", self.temp_config_dir.join("config"));
        cmd.env("XDG_CACHE_HOME", self.temp_config_dir.join("cache"));
        cmd.env("XDG_DATA_HOME", self.temp_config_dir.join("data"));
        cmd.env("XDG_STATE_HOME", self.temp_config_dir.join("state"));
        if std::env::var_os("CONFLUX_LANG").is_none() {
            cmd.env("CONFLUX_LANG", "en");
        }
        cmd
    }
}

impl Drop for HeadlessDisplay {
    fn drop(&mut self) {
        if let HeadlessBackend::GnomeHeadless {
            child, socket_name, ..
        } = &mut self.backend
        {
            // Kill the entire process group (`-<pid>`) so `dbus-run-session`'s children
            // (`dbus-daemon`, `gnome-shell --headless`, `xdg-desktop-portal*`) never leak
            // across headless UI test runs and exhaust UID D-Bus connection limits.
            let pgid = format!("-{}", child.id());
            let _ = Command::new("kill")
                .args(["-TERM", "--", &pgid])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            std::thread::sleep(Duration::from_millis(150));
            let _ = Command::new("kill")
                .args(["-KILL", "--", &pgid])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let _ = child.kill();
            let _ = child.wait();
            if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR") {
                let _ = std::fs::remove_file(Path::new(&runtime_dir).join(socket_name));
            }
        }
        let _ = std::fs::remove_dir_all(&self.temp_config_dir);
    }
}

/// Pure-Rust PATH search (no `which` subprocess, works on minimal Arch/Alpine/NixOS/Fedora).
pub fn find_in_path(name: &str) -> Option<PathBuf> {
    let candidate = Path::new(name);
    if candidate.is_absolute() && is_executable_file(candidate) {
        return Some(candidate.to_path_buf());
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let full = dir.join(name);
        if is_executable_file(&full) {
            return Some(full);
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        (meta.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

pub fn find_dbus_run_session() -> Option<String> {
    find_in_path("dbus-run-session").map(|p| p.to_string_lossy().into_owned())
}

pub fn command_exists(name: &str) -> bool {
    find_in_path(name).is_some()
}
