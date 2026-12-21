#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
CERTS_DIR="$SCRIPT_DIR/certs"
COMPOSE_FILE="$SCRIPT_DIR/matrix/docker-compose.yml"
MATRIX_PORT="${MATRIX_PORT:-8445}"

if [[ -z "${MATRIX_ICE_IP:-}" ]]; then
    MATRIX_ICE_IP="$(ip -4 route get 1.1.1.1 2>/dev/null | awk '{for(i=1;i<=NF;i++) if($i=="src") {print $(i+1); exit}}' || true)"
    if [[ -z "$MATRIX_ICE_IP" ]]; then
        MATRIX_ICE_IP="$(hostname -I 2>/dev/null | awk '{print $1}' || true)"
    fi
    MATRIX_ICE_IP="${MATRIX_ICE_IP:-127.0.0.1}"
fi
export MATRIX_ICE_IP

usage() {
    cat <<EOF
Usage: $(basename "$0") <command>

Commands:
  up          Start minimal local MatrixRTC / Element Call stack (https://localhost:${MATRIX_PORT})
  down        Stop and remove local MatrixRTC containers and volumes
  status      Show container status, .well-known discovery, and Synapse health
  logs [svc]  Show container logs
  test        Run Conflux live MatrixRTC core + real headless GTK4 UI tests
EOF
}

ensure_matrix_cert() {
    "$SCRIPT_DIR/bbb-ctl.sh" certs >/dev/null
    if [[ ! -f "$CERTS_DIR/matrix.crt" || ! -f "$CERTS_DIR/matrix.key" ]]; then
        echo "[matrix-ctl] Generating TLS cert for localhost + matrix.local signed by local CA ..."
        openssl req -new -newkey rsa:2048 -nodes \
            -keyout "$CERTS_DIR/matrix.key" \
            -out "$CERTS_DIR/matrix.csr" \
            -subj "/CN=matrix.local" >/dev/null 2>&1
        cat > "$CERTS_DIR/matrix.ext" <<EXT
authorityKeyIdentifier=keyid,issuer
basicConstraints=CA:FALSE
keyUsage=digitalSignature,keyEncipherment
extendedKeyUsage=serverAuth
subjectAltName=DNS:localhost,DNS:matrix.local,IP:127.0.0.1
EXT
        openssl x509 -req -in "$CERTS_DIR/matrix.csr" \
            -CA "$CERTS_DIR/ca.crt" -CAkey "$CERTS_DIR/ca.key" -CAcreateserial \
            -out "$CERTS_DIR/matrix.crt" -days 365 -sha256 \
            -extfile "$CERTS_DIR/matrix.ext" >/dev/null 2>&1
        rm -f "$CERTS_DIR/matrix.csr" "$CERTS_DIR/matrix.ext"
    fi
}

cmd_up() {
    ensure_matrix_cert
    echo "[matrix-ctl] Starting local MatrixRTC / Element Call stack (ICE IP: $MATRIX_ICE_IP, HTTPS: https://localhost:${MATRIX_PORT}) ..."
    docker compose -f "$COMPOSE_FILE" up -d
    echo "[matrix-ctl] Waiting for Synapse + lk-jwt-service + LiveKit + Caddy ..."
    for _ in $(seq 1 45); do
        if curl -sk --max-time 3 "https://localhost:${MATRIX_PORT}/.well-known/matrix/client" | grep -q "rtc_foci" \
           && curl -sk --max-time 3 "https://localhost:${MATRIX_PORT}/_matrix/client/versions" | grep -q "v1."; then
            echo "[matrix-ctl] MatrixRTC / Element Call stack is READY at https://localhost:${MATRIX_PORT}!"
            return 0
        fi
        sleep 2
    done
    echo "[matrix-ctl] Timed out waiting for MatrixRTC stack!" >&2
    docker compose -f "$COMPOSE_FILE" logs --tail=40 >&2
    return 1
}

cmd_down() {
    docker compose -f "$COMPOSE_FILE" down -v --remove-orphans
}

cmd_status() {
    docker compose -f "$COMPOSE_FILE" ps
    echo -n ".well-known/matrix/client: "
    curl -sk --max-time 3 "https://localhost:${MATRIX_PORT}/.well-known/matrix/client" | grep -q "rtc_foci" && echo "OK" || echo "DOWN"
    echo -n "Synapse /_matrix/client/versions: "
    curl -sk --max-time 3 "https://localhost:${MATRIX_PORT}/_matrix/client/versions" | grep -q "v1." && echo "OK" || echo "DOWN"
}

cmd_logs() {
    shift || true
    docker compose -f "$COMPOSE_FILE" logs --tail=80 "$@"
}

cmd_test() {
    local room="conflux-matrix-live-$(date +%s)"
    local url="matrix://localhost:${MATRIX_PORT}/${room}"
    local url_ui="matrix://localhost:${MATRIX_PORT}/${room}-ui"
    echo "=== [MATRIX-RTC LIVE] Running live multi-peer core + OpenID/JWT + LiveKit SFU + Matrix chat/reactions suite against ${url} ==="
    (
        cd "$REPO_ROOT"
        SSL_CERT_FILE="$CERTS_DIR/ca.crt" \
        CONFLUX_LIVE_MATRIX_URL="$url" \
        CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" \
        cargo test -p conflux-core --test live_matrix_av -- --ignored --nocapture
    )
    echo ""
    echo "=== [MATRIX-RTC GTK4 UI LIVE] Running real headless GTK4 desktop binary against ${url_ui} ==="
    (
        cd "$REPO_ROOT"
        SSL_CERT_FILE="$CERTS_DIR/ca.crt" \
        CONFLUX_LIVE_MATRIX_URL="$url_ui" \
        CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" \
        cargo test -p conflux-ui --test ui_e2e headless_gtk4_ui_live_matrix_e2e -- --ignored --nocapture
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
