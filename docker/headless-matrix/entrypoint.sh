#!/usr/bin/env bash
set -euo pipefail

PROFILE="${1:-${CONFLUX_MATRIX_PROFILE:-minimal-nogpu-vp8}}"
BIN="${CONFLUX_BIN:-/usr/local/bin/conflux}"

if [[ ! -x "$BIN" ]]; then
    echo "ERROR: Conflux binary not found or not executable at $BIN" >&2
    exit 1
fi

export HOME="/tmp/conflux-matrix-home"
export XDG_CONFIG_HOME="$HOME/.config"
export XDG_CACHE_HOME="$HOME/.cache"
export XDG_DATA_HOME="$HOME/.local/share"
export XDG_RUNTIME_DIR="/tmp/conflux-matrix-run"
mkdir -p "$XDG_CONFIG_HOME" "$XDG_CACHE_HOME" "$XDG_DATA_HOME" "$XDG_RUNTIME_DIR"
chmod 700 "$XDG_RUNTIME_DIR"

export CONFLUX_FAKE_MEDIA=1
export LIBGL_ALWAYS_SOFTWARE=1
export MESA_LOADER_DRIVER_OVERRIDE=llvmpipe
export NO_AT_BRIDGE=1
export GTK_A11Y=none
export RUST_LOG="${RUST_LOG:-info,zbus::proxy=error}"

echo "================================================================"
echo "[matrix] Starting Tier 1 headless profile: ${PROFILE}"
echo "================================================================"

run_suite_script='
set -euo pipefail
SNAP_DIR="/tmp/conflux-matrix-snaps"
rm -rf "$SNAP_DIR"
mkdir -p "$SNAP_DIR"

echo "[matrix:'"${PROFILE}"'] 1/3 Running --ux-regression-test --ux-filter R33 ..."
timeout 60s "'"$BIN"'" --no-hw-accel --ux-regression-test --ux-filter R33

echo "[matrix:'"${PROFILE}"'] 2/3 Running --ux-regression-test --ux-filter R34 ..."
timeout 60s "'"$BIN"'" --no-hw-accel --ux-regression-test --ux-filter R34

echo "[matrix:'"${PROFILE}"'] 3/3 Capturing 21 UI snapshots via --snapshot-dir ..."
timeout 90s "'"$BIN"'" --no-hw-accel --snapshot-dir "$SNAP_DIR"
PNG_COUNT=$(find "$SNAP_DIR" -maxdepth 1 -name "*.png" -size +0c | wc -l)
echo "[matrix:'"${PROFILE}"'] Captured ${PNG_COUNT} non-empty PNG snapshots"
if (( PNG_COUNT < 21 )); then
    echo "ERROR: Expected 21 UI snapshots, got ${PNG_COUNT}" >&2
    ls -la "$SNAP_DIR" >&2 || true
    exit 1
fi
echo "[matrix:'"${PROFILE}"'] ALL CHECKS PASSED!"
'

wait_for_x11_display() {
    local disp="$1"
    local deadline=$((SECONDS + 15))
    while (( SECONDS < deadline )); do
        if [[ -S "/tmp/.X11-unix/X${disp#:}" ]]; then
            export DISPLAY="$disp"
            echo "[matrix:${PROFILE}] X11 display ready on DISPLAY=${DISPLAY}"
            return 0
        fi
        sleep 0.2
    done
    echo "ERROR: Timed out waiting for X11 display $disp" >&2
    return 1
}

case "$PROFILE" in
    sway)
        export WLR_BACKENDS=headless
        export WLR_LIBINPUT_NO_DEVICES=1
        export WLR_RENDERER=pixman
        export WLR_HEADLESS_OUTPUTS=2
        export XDG_SESSION_TYPE=wayland
        export XDG_CURRENT_DESKTOP=sway
        export GDK_BACKEND=wayland
        export GSK_RENDERER=cairo
        export GTK_ICON_THEME=hicolor

        cat > /tmp/sway-matrix.conf <<'EOF'
output HEADLESS-1 mode 1920x1080@60Hz position 0,0 scale 1.25
output HEADLESS-2 mode 1366x768@60Hz position 1536,0 scale 1
EOF
        dbus-run-session -- bash -c '
            set -euo pipefail
            sway --unsupported-gpu -c /tmp/sway-matrix.conf >/tmp/sway.log 2>&1 &
            COMP_PID=$!
            trap "kill $COMP_PID 2>/dev/null || true" EXIT
            deadline=$((SECONDS + 20))
            while (( SECONDS < deadline )); do
                for sock in "$XDG_RUNTIME_DIR"/wayland-*; do
                    if [[ -S "$sock" ]]; then
                        export WAYLAND_DISPLAY="$(basename "$sock")"
                        break 2
                    fi
                done
                sleep 0.2
            done
            if [[ -z "${WAYLAND_DISPLAY:-}" ]]; then
                echo "ERROR: sway failed to expose Wayland socket" >&2
                cat /tmp/sway.log >&2 || true
                exit 1
            fi
            export SWAYSOCK="$(ls "$XDG_RUNTIME_DIR"/sway-ipc.*.sock 2>/dev/null | head -n1 || true)"
            echo "[matrix:sway] Ready: WAYLAND_DISPLAY=${WAYLAND_DISPLAY} SWAYSOCK=${SWAYSOCK}"
            '"$run_suite_script"'
        '
        ;;

    kwin)
        export XDG_SESSION_TYPE=wayland
        export XDG_CURRENT_DESKTOP=KDE
        export GDK_BACKEND=wayland
        export GSK_RENDERER=cairo
        export GTK_ICON_THEME=breeze
        export QT_QPA_PLATFORM=offscreen
        export KWIN_COMPOSE=Q

        dbus-run-session -- bash -c '
            set -euo pipefail
            kwin_wayland --virtual --width 1920 --height 1080 --socket wayland-kwin >/tmp/kwin.log 2>&1 &
            COMP_PID=$!
            trap "kill $COMP_PID 2>/dev/null || true" EXIT
            deadline=$((SECONDS + 25))
            while (( SECONDS < deadline )); do
                if [[ -S "$XDG_RUNTIME_DIR/wayland-kwin" ]]; then
                    export WAYLAND_DISPLAY="wayland-kwin"
                    break
                fi
                sleep 0.25
            done
            if [[ -z "${WAYLAND_DISPLAY:-}" ]]; then
                echo "ERROR: kwin_wayland failed to expose wayland-kwin socket" >&2
                cat /tmp/kwin.log >&2 || true
                exit 1
            fi
            echo "[matrix:kwin] Ready: WAYLAND_DISPLAY=${WAYLAND_DISPLAY}"
            '"$run_suite_script"'
        '
        ;;

    x11-hicolor)
        export XDG_SESSION_TYPE=x11
        export XDG_CURRENT_DESKTOP=XFCE
        export GDK_BACKEND=x11
        export GSK_RENDERER=cairo
        export GTK_ICON_THEME=hicolor

        Xvfb :99 -screen 0 1366x768x24 -ac +extension RANDR >/tmp/xvfb.log 2>&1 &
        XVFB_PID=$!
        trap 'kill "$XVFB_PID" 2>/dev/null || true' EXIT
        wait_for_x11_display ":99"

        dbus-run-session -- bash -c '
            set -euo pipefail
            openbox >/tmp/openbox.log 2>&1 &
            WM_PID=$!
            pulseaudio --daemonize=yes --exit-idle-time=-1 --disallow-exit >/tmp/pulse.log 2>&1 || true
            pactl load-module module-null-sink sink_name=conflux_virtual sink_properties=device.description=ConfluxVirtualSpeaker >/dev/null 2>&1 || true
            trap "kill $WM_PID 2>/dev/null || true; pulseaudio --kill 2>/dev/null || true" EXIT
            sleep 0.5
            echo "[matrix:x11-hicolor] Ready: DISPLAY=${DISPLAY} GTK_ICON_THEME=${GTK_ICON_THEME}"
            pactl list short sources 2>/dev/null || true
            '"$run_suite_script"'
        '
        ;;

    minimal-nogpu-vp8)
        export XDG_SESSION_TYPE=x11
        export GDK_BACKEND=x11
        export VK_ICD_FILENAMES=/dev/null
        export GTK_ICON_THEME=hicolor
        # Intentionally leave GSK_RENDERER unset to prove `--no-hw-accel` auto-selects Cairo!
        unset GSK_RENDERER || true

        Xvfb :98 -screen 0 1280x720x24 -ac >/tmp/xvfb-min.log 2>&1 &
        XVFB_PID=$!
        trap 'kill "$XVFB_PID" 2>/dev/null || true' EXIT
        wait_for_x11_display ":98"

        dbus-run-session -- bash -c '
            set -euo pipefail
            echo "[matrix:minimal-nogpu-vp8] Ready: DISPLAY=${DISPLAY} VK_ICD_FILENAMES=${VK_ICD_FILENAMES} (GSK_RENDERER unset)"
            '"$run_suite_script"'
        '
        ;;

    *)
        echo "Unknown matrix profile: $PROFILE (expected: sway|kwin|x11-hicolor|minimal-nogpu-vp8)" >&2
        exit 2
        ;;
esac
