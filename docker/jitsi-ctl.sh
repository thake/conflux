#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
CERTS_DIR="$SCRIPT_DIR/certs"
COMPOSE_FILE="$SCRIPT_DIR/jitsi/docker-compose.yml"
JITSI_PORT="${JITSI_PORT:-8444}"

if [[ -z "${JITSI_ICE_IP:-}" ]]; then
    JITSI_ICE_IP="$(ip -4 route get 1.1.1.1 2>/dev/null | awk '{for(i=1;i<=NF;i++) if($i=="src") {print $(i+1); exit}}' || true)"
    if [[ -z "$JITSI_ICE_IP" ]]; then
        JITSI_ICE_IP="$(hostname -I 2>/dev/null | awk '{print $1}' || true)"
    fi
    JITSI_ICE_IP="${JITSI_ICE_IP:-127.0.0.1}"
fi
export JITSI_ICE_IP

usage() {
    cat <<EOF
Usage: $(basename "$0") <command>

Commands:
  up          Start minimal local Jitsi Meet stack (https://localhost:${JITSI_PORT})
  down        Stop and remove local Jitsi Meet containers
  status      Show Jitsi container status and /config.js + JVB health
  logs [svc]  Show container logs
  test        Run Conflux live Jitsi Meet core + real headless GTK4 UI tests
EOF
}

cmd_up() {
    "$SCRIPT_DIR/bbb-ctl.sh" certs >/dev/null
    echo "[jitsi-ctl] Starting local Jitsi Meet stack (ICE IP: $JITSI_ICE_IP, HTTPS: https://localhost:${JITSI_PORT}) ..."
    docker compose -f "$COMPOSE_FILE" up -d
    echo "[jitsi-ctl] Waiting for Jitsi web + Prosody + Jicofo + JVB to become ready ..."
    for i in $(seq 1 60); do
        if curl -sk --max-time 3 "https://localhost:${JITSI_PORT}/config.js" | grep -q "meet.jitsi" \
           && curl -sf --max-time 3 "http://127.0.0.1:8085/about/health" >/dev/null 2>&1 \
           && docker logs conflux-jitsi-jicofo-1 2>&1 | grep -q "Added new videobridge"; then
            echo "[jitsi-ctl] Jitsi Meet stack is READY at https://localhost:${JITSI_PORT}!"
            return 0
        fi
        sleep 2
    done
    echo "[jitsi-ctl] Timed out waiting for Jitsi Meet stack!" >&2
    docker compose -f "$COMPOSE_FILE" ps >&2
    return 1
}

cmd_down() {
    docker compose -f "$COMPOSE_FILE" down -v --remove-orphans
}

cmd_status() {
    docker compose -f "$COMPOSE_FILE" ps
    echo -n "Web /config.js: "
    curl -sk --max-time 3 "https://localhost:${JITSI_PORT}/config.js" | grep -q "meet.jitsi" && echo "OK" || echo "DOWN"
    echo -n "JVB health:     "
    curl -sf --max-time 3 "http://127.0.0.1:8085/about/health" && echo " OK" || echo "DOWN"
}

cmd_logs() {
    shift || true
    docker compose -f "$COMPOSE_FILE" logs --tail=80 "$@"
}

cmd_test() {
    local room="conflux-jitsi-live-$(date +%s)"
    local url="https://localhost:${JITSI_PORT}/${room}"
    echo "=== [JITSI LIVE] Running live multi-peer core + media + collaboration suite against ${url} ==="
    (
        cd "$REPO_ROOT"
        SSL_CERT_FILE="$CERTS_DIR/ca.crt" \
        CONFLUX_LIVE_JITSI_URL="$url" \
        CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" \
        cargo test -p conflux-core --test live_jitsi_av -- --ignored --nocapture
    )
    local ui_url="https://localhost:${JITSI_PORT}/${room}-ui"
    echo ""
    echo "=== [JITSI GTK4 UI LIVE] Running real headless GTK4 desktop binary against ${ui_url} ==="
    (
        cd "$REPO_ROOT"
        SSL_CERT_FILE="$CERTS_DIR/ca.crt" \
        CONFLUX_LIVE_JITSI_URL="$ui_url" \
        CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" \
        cargo test -p conflux-ui --test ui_e2e headless_gtk4_ui_live_jitsi_e2e -- --ignored --nocapture
    )
}

case "${1:-}" in
    up) cmd_up ;;
    down) cmd_down ;;
    status) cmd_status ;;
    logs) cmd_logs "$@" ;;
    test) cmd_test ;;
    *) usage; exit 1 ;;
esac
