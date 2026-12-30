mod common;

use std::path::Path;
use std::process::{Command, Stdio};

const ATSPI_SMOKE_PY: &str = r#"
import os
import signal
import subprocess
import sys
import time

import gi
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi


def iter_tree(node, depth=0):
    if node is None or depth > 25:
        return
    try:
        node.clear_cache()
    except Exception:
        pass
    yield node
    try:
        count = node.get_child_count()
    except Exception:
        return
    for i in range(count):
        try:
            child = node.get_child_at_index(i)
        except Exception:
            continue
        if child is not None:
            yield from iter_tree(child, depth + 1)


def dump_tree(root, max_nodes=40):
    lines = []
    for idx, node in enumerate(iter_tree(root)):
        if idx >= max_nodes:
            lines.append("... (truncated)")
            break
        try:
            lines.append(f"  - role={node.get_role_name()!r} name={node.get_name()!r}")
        except Exception:
            pass
    return "\n".join(lines)


def find_node(root, *, name=None, name_contains=None, role=None, clickable=False):
    for node in iter_tree(root):
        try:
            n = node.get_name() or ""
            r = node.get_role_name() or ""
        except Exception:
            continue
        if role is not None and r != role:
            continue
        if name is not None and n != name:
            continue
        if name_contains is not None and name_contains not in n:
            continue
        if clickable:
            act = node.get_action_iface()
            if act is None or act.get_n_actions() == 0:
                continue
        return node
    return None


def click_accessible(node, label):
    action = node.get_action_iface()
    if action is None or action.get_n_actions() == 0:
        raise RuntimeError(f"Accessible node '{label}' has no clickable AT-SPI Action")
    if not action.do_action(0):
        raise RuntimeError(f"AT-SPI do_action(0) returned False for '{label}'")


def select_sidebar_row(settings_win, label):
    """Select a GNOME Settings-style sidebar ListBoxRow by accessible name."""
    row = wait_for(
        f"Settings sidebar item '{label}'",
        lambda: find_node(settings_win, name=label, role="list item"),
        timeout=5.0,
        debug_root=settings_win,
    )
    # Try AT-SPI Action first, then fall back to Selection iface on parent list box
    act = row.get_action_iface()
    if act is not None and act.get_n_actions() > 0:
        if act.do_action(0):
            return
    parent = row.get_parent()
    if parent is not None:
        sel = parent.get_selection_iface()
        if sel is not None:
            idx = row.get_index_in_parent()
            if idx >= 0 and sel.select_child(idx):
                return
    raise RuntimeError(f"Could not activate sidebar row '{label}' via AT-SPI Action or Selection")


def wait_for(desc, predicate, timeout=10.0, debug_root=None):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        res = predicate()
        if res is not None:
            return res
        time.sleep(0.2)
    extra = f"\nTree snapshot:\n{dump_tree(debug_root)}" if debug_root is not None else ""
    raise RuntimeError(f"Timed out waiting for: {desc}{extra}")


def main():
    conflux_bin = sys.argv[1]
    env = os.environ.copy()
    env["GTK_A11Y"] = "atspi"

    # Start isolated AT-SPI bus launcher inside this dbus-run-session (Debian, Ubuntu, Fedora, Arch, NixOS)
    import shutil
    launcher_bin = os.environ.get("AT_SPI_BUS_LAUNCHER")
    if not launcher_bin or not os.path.exists(launcher_bin):
        launcher_bin = shutil.which("at-spi-bus-launcher")
    if not launcher_bin:
        for cand in (
            "/usr/libexec/at-spi-bus-launcher",
            "/usr/lib/at-spi2-core/at-spi-bus-launcher",
            "/usr/lib/at-spi-bus-launcher",
        ):
            if os.path.exists(cand):
                launcher_bin = cand
                break
    if launcher_bin is None:
        raise RuntimeError("at-spi-bus-launcher not found")

    launcher = subprocess.Popen(
        [launcher_bin, "--launch-immediately"],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    time.sleep(0.4)

    app_proc = subprocess.Popen(
        [conflux_bin],
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
    )

    try:
        desktop = Atspi.get_desktop(0)

        def get_conflux_app():
            for i in range(desktop.get_child_count()):
                a = desktop.get_child_at_index(i)
                if a is not None and "conflux" in (a.get_name() or "").lower():
                    if a.get_child_count() > 0:
                        return a
            return None

        app = wait_for("Conflux AT-SPI application", get_conflux_app, timeout=12.0)
        main_win = wait_for(
            "Conflux main frame",
            lambda: next(
                (
                    app.get_child_at_index(i)
                    for i in range(app.get_child_count())
                    if (app.get_child_at_index(i).get_name() or "") == "Conflux"
                ),
                None,
            ),
            timeout=6.0,
        )
        print("[atspi] Found main window:", main_win.get_name())

        # 1. Verify Join Now button & icon-only Pre-Join buttons are accessible by name
        join_btn = wait_for(
            "Join Now button",
            lambda: find_node(main_win, name="Join Now", role="button"),
            timeout=5.0,
            debug_root=main_win,
        )
        assert join_btn is not None
        for btn_label in (
            "Save Room",
            "How to find meeting links for each platform",
            "Audio & Video Settings",
        ):
            btn_node = wait_for(
                f"Pre-Join icon button '{btn_label}'",
                lambda bl=btn_label: find_node(main_win, name=bl, role="button"),
                timeout=3.0,
                debug_root=main_win,
            )
            assert btn_node is not None
        print("[atspi] Verified Pre-Join 'Join Now' and icon-only accessible buttons")

        # 2. Find and click the Settings gear button via AT-SPI Action
        settings_btn = wait_for(
            "Settings button",
            lambda: find_node(main_win, name="Settings", role="button"),
            timeout=5.0,
        )
        click_accessible(settings_btn, "Settings")
        print("[atspi] Clicked 'Settings' via AT-SPI Action")

        # 3. Verify the tabbed Settings dialog window appears in AT-SPI tree
        settings_win = wait_for(
            "Settings — Conflux window",
            lambda: next(
                (
                    app.get_child_at_index(i)
                    for i in range(app.get_child_count())
                    if "Settings" in (app.get_child_at_index(i).get_name() or "")
                ),
                None,
            ),
            timeout=6.0,
        )
        print("[atspi] Opened dialog window:", settings_win.get_name())

        # 4. Select 'Audio' sidebar page and verify Test Mic button is accessible
        select_sidebar_row(settings_win, "Audio")
        wait_for(
            "Test Mic button in Audio page",
            lambda: find_node(settings_win, name="Test Mic", role="button"),
            timeout=5.0,
            debug_root=settings_win,
        )
        print("[atspi] Verified 'Audio' sidebar page controls")

        # 5. Switch to 'Background' page via AT-SPI and verify all 7 background radio buttons
        select_sidebar_row(settings_win, "Background")
        print("[atspi] Switched to 'Background' sidebar page via AT-SPI")

        for radio_name in (
            "Off (Original Background)",
            "Soft Blur",
            "Strong Blur",
            "Modern Office",
            "Warm Studio",
            "Minimal Gradient",
            "Custom Image",
        ):
            r = wait_for(
                f"Background radio '{radio_name}'",
                lambda rn=radio_name: find_node(
                    settings_win, name=rn, role="radio button"
                ),
                timeout=5.0,
                debug_root=settings_win,
            )
            if radio_name == "Off (Original Background)":
                ss = r.get_state_set()
                if not ss.contains(Atspi.StateType.CHECKED):
                    raise RuntimeError(
                        "Expected 'Off (Original Background)' radio button to be CHECKED by default"
                    )
        print("[atspi] Verified all 7 Background radio buttons & default CHECKED state")

        # 6. Switch to 'Shortcuts' & 'Notifications' pages via AT-SPI
        select_sidebar_row(settings_win, "Shortcuts")
        wait_for(
            "Reset to Defaults button in Shortcuts page",
            lambda: find_node(settings_win, name="Reset to Defaults", role="button"),
            timeout=5.0,
            debug_root=settings_win,
        )
        print("[atspi] Verified 'Shortcuts' page & 'Reset to Defaults' button via AT-SPI")

        select_sidebar_row(settings_win, "Notifications")
        wait_for(
            "Test Sound button in Notifications page",
            lambda: find_node(settings_win, name_contains="Test", role="button"),
            timeout=5.0,
            debug_root=settings_win,
        )
        print("[atspi] Verified 'Notifications' page controls via AT-SPI")

        # 7. Switch to 'Meeting Links' help page and 'Video & Sharing' page via AT-SPI
        select_sidebar_row(settings_win, "Meeting Links")
        wait_for(
            "Meeting Links heading in Help page",
            lambda: find_node(settings_win, name_contains="Meeting Links", role="label"),
            timeout=5.0,
            debug_root=settings_win,
        )
        print("[atspi] Verified 'Meeting Links' help page via AT-SPI")

        select_sidebar_row(settings_win, "Video & Sharing")
        wait_for(
            "Test Local Video button in Video & Sharing page",
            lambda: find_node(settings_win, name="Test Local Video", role="button"),
            timeout=5.0,
            debug_root=settings_win,
        )
        print("[atspi] Verified 'Video & Sharing' page via AT-SPI")

    finally:
        if app_proc.poll() is None:
            app_proc.send_signal(signal.SIGTERM)
            try:
                app_proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                app_proc.kill()
        launcher.terminate()
        try:
            launcher.wait(timeout=3)
        except subprocess.TimeoutExpired:
            launcher.kill()


if __name__ == "__main__":
    main()
"#;

fn system_python_with_atspi() -> Option<&'static str> {
    for py in ["/usr/bin/python3", "python3"] {
        let ok = Command::new(py)
            .args([
                "-c",
                "import gi; gi.require_version('Atspi', '2.0'); from gi.repository import Atspi",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            return Some(py);
        }
    }
    None
}

fn find_dbus_run_session() -> Option<&'static str> {
    ["/usr/bin/dbus-run-session", "dbus-run-session"]
        .into_iter()
        .find(|&bin| Path::new(bin).exists() || common::command_exists(bin))
}

/// Tier 2 headless black-box AT-SPI2 accessibility smoke test:
/// Drives the real `conflux` GTK4 window strictly through the Linux AT-SPI2 accessibility bus
/// inside an isolated `dbus-run-session` + headless display server (never touching the live desktop).
#[test]
fn headless_atspi_accessibility_smoke_test() {
    let Some(python) = system_python_with_atspi() else {
        eprintln!("Skipping AT-SPI2 smoke test: python3-gi + gir1.2-atspi-2.0 not available");
        return;
    };
    let Some(dbus_run_session) = find_dbus_run_session() else {
        eprintln!("Skipping AT-SPI2 smoke test: dbus-run-session not available");
        return;
    };
    let Some(headless) = common::HeadlessDisplay::start() else {
        eprintln!(
            "Skipping AT-SPI2 smoke test: neither xvfb-run nor gnome-shell --headless is available"
        );
        return;
    };

    let bin = env!("CARGO_BIN_EXE_conflux");
    let output = headless
        .command(dbus_run_session, &["--", python, "-c", ATSPI_SMOKE_PY, bin])
        .output()
        .expect("failed to execute headless AT-SPI2 smoke test");

    if !output.status.success() {
        panic!(
            "headless AT-SPI2 smoke test failed with {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}
