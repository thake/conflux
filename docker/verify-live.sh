#!/usr/bin/env bash
# Unified live Docker verification runner for Conflux.
#
# Starts the requested local protocol stack, runs Conflux's live verification
# suite (including headless GTK4 UI interop where available), and guarantees
# clean container teardown on exit unless `--keep-up` is specified.
#
# Usage:
#   ./docker/verify-live.sh <bbb3|bbb4|jitsi|matrix|livekit> [--keep-up]
#   make verify-live PROTO=bbb4

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

usage() {
    cat <<EOF
Usage: $(basename "$0") <bbb3|bbb4|jitsi|matrix|livekit> [--keep-up]

Protocols:
  bbb3     Start local BBB 3.0 stack, run live UI interop & capabilities, then tear down
  bbb4     Start local BBB 4.0 stack, run live UI interop & capabilities, then tear down
  jitsi    Start local Jitsi Meet stack, run live Rust + headless GTK4 UI E2E, then tear down
  matrix   Start local MatrixRTC / Element Call stack, run live Rust + GTK4 UI E2E, then tear down
  livekit  Start local BBB 4.0 LiveKit server, run live Standalone LiveKit GTK4 UI E2E, then tear down

Options:
  --keep-up  Leave the Docker stack running after verification completes
EOF
}

PROTO="${1:-}"
KEEP_UP="0"
if [[ "${2:-}" == "--keep-up" ]]; then
    KEEP_UP="1"
fi

if [[ -z "$PROTO" || "$PROTO" == "-h" || "$PROTO" == "--help" ]]; then
    usage
    exit 0
fi

cleanup() {
    if [[ "$KEEP_UP" == "1" ]]; then
        echo "[verify-live] --keep-up set; leaving '$PROTO' stack running."
        return
    fi
    echo "[verify-live] Tearing down '$PROTO' stack cleanly..."
    case "$PROTO" in
        bbb3) "$SCRIPT_DIR/bbb-ctl.sh" down v3 || true ;;
        bbb4|livekit) "$SCRIPT_DIR/bbb-ctl.sh" down v4 || true ;;
        jitsi) "$SCRIPT_DIR/jitsi-ctl.sh" down || true ;;
        matrix) "$SCRIPT_DIR/matrix-ctl.sh" down || true ;;
    esac
}

trap cleanup EXIT

case "$PROTO" in
    bbb3)
        "$SCRIPT_DIR/bbb-ctl.sh" up v3
        "$SCRIPT_DIR/bbb-ctl.sh" capabilities v3
        "$SCRIPT_DIR/bbb-ctl.sh" ui-live v3
        ;;
    bbb4)
        "$SCRIPT_DIR/bbb-ctl.sh" up v4
        "$SCRIPT_DIR/bbb-ctl.sh" capabilities v4
        "$SCRIPT_DIR/bbb-ctl.sh" ui-live v4
        ;;
    jitsi)
        "$SCRIPT_DIR/jitsi-ctl.sh" up
        "$SCRIPT_DIR/jitsi-ctl.sh" test
        ;;
    matrix)
        "$SCRIPT_DIR/matrix-ctl.sh" up
        "$SCRIPT_DIR/matrix-ctl.sh" test
        ;;
    livekit)
        "$SCRIPT_DIR/bbb-ctl.sh" up v4
        "$SCRIPT_DIR/bbb-ctl.sh" livekit
        ;;
    *)
        echo "ERROR: Unknown protocol '$PROTO'" >&2
        usage >&2
        exit 2
        ;;
esac

echo "[verify-live] PASS: Live verification succeeded for '$PROTO'."
