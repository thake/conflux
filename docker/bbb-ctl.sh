#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CERTS_DIR="$SCRIPT_DIR/certs"

BBB3_PORT="${BBB3_PORT:-8443}"
BBB4_PORT="${BBB4_PORT:-9443}"
BBB3_DOMAIN="${BBB3_DOMAIN:-localhost:${BBB3_PORT}}"
BBB4_DOMAIN="${BBB4_DOMAIN:-localhost:${BBB4_PORT}}"
BBB3_SECRET="${BBB3_SECRET:-conflux-bbb3-test-secret-0123456789abcdef}"
BBB4_SECRET="${BBB4_SECRET:-conflux-bbb4-test-secret-0123456789abcdef}"
# Chrome/libwebrtc refuses remote 127.0.0.1 ICE candidates against LAN local candidates;
# auto-detect primary non-loopback IPv4 so WebRTC ICE succeeds in all browsers and Rust clients.
detect_lan_ipv4() {
    if command -v python3 >/dev/null 2>&1; then
        python3 - <<'PY' 2>/dev/null || true
import os, socket, subprocess, re
# Try local interface enumeration first without requiring internet reachability
try:
    out = subprocess.check_output(["ip", "-o", "-4", "addr", "show", "scope", "global"], text=True, stderr=subprocess.DEVNULL)
    for line in out.splitlines():
        parts = line.split()
        if len(parts) >= 4:
            iface = parts[1]
            ip = parts[3].split("/")[0]
            if not iface.startswith(("docker", "br-", "virbr", "veth", "lo")):
                print(ip)
                raise SystemExit(0)
except Exception:
    pass
PY
        return
    fi
    ip -o -4 addr show scope global 2>/dev/null | awk '$2 !~ /^(docker|br-|virbr|veth|lo)/ {split($4,a,"/"); print a[1]; exit}' || true
}
if [[ -z "${BBB_ICE_IP:-}" ]]; then
    BBB_ICE_IP="$(detect_lan_ipv4 | head -n 1 || true)"
    BBB_ICE_IP="${BBB_ICE_IP:-127.0.0.1}"
fi
export BBB_ICE_IP

usage() {
    cat <<EOF
Usage: $(basename "$0") <command> [args...]

Commands:
  certs                                  Generate local CA and TLS certs for localhost/127.0.0.1
  up <v3|v4|all>                         Start minimal BBB 3.0 and/or 4.0 stack and wait until ready
  down <v3|v4|all>                       Stop and remove containers + ephemeral volumes
  status                                 Show container status, API health, and resource usage
  logs <v3|v4> [service...]              Show container logs
  verify [v3|v4|all]                     Verify official BBB HTML5 webclients (audio, video, screenshare)
  interop [v3|v4|all] [out-dir]          Bidirectional pixel/audio Conflux <-> BBB HTML5 webclient interop test
  multiparty [v3|v4|all] [out-dir]       Multi-participant (3-4 peers) + media toggle state-machine test suite
  ui-live [v3|v4|all] [out-dir]          Real headless GTK4 desktop UI interop test against BBB HTML5 browser
  capabilities [v3|v4|all]               Run live BBB 3.0/4.0 capability tests (chat, typing, hand, polls, breakouts)
  livekit                                Run live Standalone LiveKit (core multi-party + real GTK4 UI) Docker E2E suite
  test [v3|v4|all]                       Run Conflux live BBB integration tests against local Docker stacks
  create-join <v3|v4> <meeting-id> <name> [MODERATOR|VIEWER]
                                         Create meeting via BBB API and print signed join URL
EOF
}

ensure_certs() {
    if [[ -f "$CERTS_DIR/ca.crt" && -f "$CERTS_DIR/server.crt" && -f "$CERTS_DIR/server.key" ]]; then
        return 0
    fi
    mkdir -p "$CERTS_DIR"
    echo "[bbb-ctl] Generating local test CA and TLS certificate in $CERTS_DIR ..."

    local lan_ip=""
    lan_ip="$(detect_lan_ipv4 | head -n 1 || true)"

    local san="DNS:localhost,IP:127.0.0.1"
    if [[ -n "$lan_ip" && "$lan_ip" =~ ^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
        san="${san},IP:${lan_ip}"
    fi

    openssl req -x509 -newkey rsa:2048 -nodes \
        -keyout "$CERTS_DIR/ca.key" \
        -out "$CERTS_DIR/ca.crt" \
        -days 3650 \
        -subj "/CN=Conflux Local BBB Test CA" \
        -addext "basicConstraints=critical,CA:TRUE" \
        -addext "keyUsage=critical,keyCertSign,cRLSign" \
        2>/dev/null

    openssl req -newkey rsa:2048 -nodes \
        -keyout "$CERTS_DIR/server.key" \
        -out "$CERTS_DIR/server.csr" \
        -subj "/CN=localhost" \
        2>/dev/null

    cat > "$CERTS_DIR/server.ext" <<EXT
basicConstraints=CA:FALSE
keyUsage=digitalSignature,keyEncipherment
extendedKeyUsage=serverAuth
subjectAltName=${san}
EXT

    openssl x509 -req \
        -in "$CERTS_DIR/server.csr" \
        -CA "$CERTS_DIR/ca.crt" \
        -CAkey "$CERTS_DIR/ca.key" \
        -CAcreateserial \
        -out "$CERTS_DIR/server.crt" \
        -days 825 \
        -extfile "$CERTS_DIR/server.ext" \
        2>/dev/null

    rm -f "$CERTS_DIR/server.csr" "$CERTS_DIR/server.ext" "$CERTS_DIR/ca.srl"
    chmod 644 "$CERTS_DIR/ca.crt" "$CERTS_DIR/server.crt" "$CERTS_DIR/server.key"
    echo "[bbb-ctl] Certificates ready (SAN: ${san})"
}

compose_for() {
    local target="$1"
    shift
    case "$target" in
        v3) docker compose -f "$SCRIPT_DIR/bbb3/docker-compose.yml" "$@" ;;
        v4) docker compose -f "$SCRIPT_DIR/bbb4/docker-compose.yml" "$@" ;;
        *) echo "Unknown target: $target (expected v3, v4, or all)" >&2; exit 1 ;;
    esac
}

wait_ready() {
    local target="$1"
    local domain port
    if [[ "$target" == "v3" ]]; then
        domain="$BBB3_DOMAIN"
        port="$BBB3_PORT"
    else
        domain="$BBB4_DOMAIN"
        port="$BBB4_PORT"
    fi

    echo "[bbb-ctl] Waiting for $target (https://${domain}/bigbluebutton/api) ..."
    local i
    for i in $(seq 1 90); do
        local body=""
        body="$(curl -fsS --cacert "$CERTS_DIR/ca.crt" "https://${domain}/bigbluebutton/api" 2>/dev/null || true)"
        if [[ "$body" == *"<returncode>SUCCESS</returncode>"* ]]; then
            local ver=""
            ver="$(echo "$body" | sed -n 's/.*<bbbVersion>\([^<]*\)<\/bbbVersion>.*/\1/p')"
            echo "[bbb-ctl] $target API ready (bbbVersion=${ver:-unknown}) — waiting for GraphQL server ..."
            break
        fi
        if [[ "$i" -eq 90 ]]; then
            echo "[bbb-ctl] ERROR: $target API did not become ready within 180s" >&2
            compose_for "$target" ps >&2 || true
            exit 1
        fi
        sleep 2
    done

    for i in $(seq 1 60); do
        if compose_for "$target" exec -T bbb-graphql-server curl -fsS http://127.0.0.1:8085/healthz >/dev/null 2>&1; then
            break
        fi
        if [[ "$i" -eq 60 ]]; then
            echo "[bbb-ctl] ERROR: $target GraphQL did not become ready within 120s" >&2
            compose_for "$target" logs --tail=30 bbb-graphql-server >&2 || true
            exit 1
        fi
        sleep 2
    done

    for i in $(seq 1 30); do
        local gql_code=""
        gql_code="$(curl -sk -o /dev/null -w '%{http_code}' --cacert "$CERTS_DIR/ca.crt" "https://${domain}/graphql" 2>/dev/null || true)"
        if [[ -n "$gql_code" && "$gql_code" != "000" && "$gql_code" != "502" && "$gql_code" != "503" && "$gql_code" != "504" ]]; then
            break
        fi
        if [[ "$i" -eq 30 ]]; then
            echo "[bbb-ctl] ERROR: $target bbb-graphql-middleware did not become ready within 60s (http=$gql_code)" >&2
            compose_for "$target" logs --tail=30 bbb-graphql-middleware >&2 || true
            exit 1
        fi
        sleep 2
    done

    # Verify apps-akka <-> Redis <-> Postgres (bbb_graphql) pipeline end-to-end before returning,
    # because bbb-graphql-server drops/recreates bbb_graphql on startup while apps-akka boots.
    local secret probe_id="conflux-ready-probe-$$"
    if [[ "$target" == "v3" ]]; then
        secret="$BBB3_SECRET"
    else
        secret="$BBB4_SECRET"
    fi
    python3 - "$domain" "$secret" "$probe_id" "$CERTS_DIR/ca.crt" <<'PY'
import hashlib, ssl, sys, urllib.parse, urllib.request
domain, secret, mid, ca_path = sys.argv[1:5]
ctx = ssl.create_default_context(cafile=ca_path)
qs = urllib.parse.urlencode({"name": mid, "meetingID": mid, "attendeePW": "ap", "moderatorPW": "mp"})
cs = hashlib.sha256(("create" + qs + secret).encode()).hexdigest()
with urllib.request.urlopen(f"https://{domain}/bigbluebutton/api/create?{qs}&checksum={cs}", context=ctx, timeout=15) as r:
    xml = r.read().decode()
if "<returncode>SUCCESS</returncode>" not in xml:
    sys.stderr.write(f"probe create failed: {xml}\n")
    sys.exit(1)
PY
    for i in $(seq 1 30); do
        local cnt=""
        cnt="$(compose_for "$target" exec -T postgres psql -U postgres -d bbb_graphql -tAc "SELECT count(*) FROM meeting WHERE \"extId\"='${probe_id}';" 2>/dev/null | tr -d '[:space:]' || true)"
        if [[ "$cnt" == "1" ]]; then
            break
        fi
        if [[ "$i" -eq 30 ]]; then
            echo "[bbb-ctl] ERROR: $target apps-akka did not persist probe meeting to bbb_graphql within 30s" >&2
            compose_for "$target" logs --tail=40 apps-akka >&2 || true
            exit 1
        fi
        sleep 1
    done
    python3 - "$domain" "$secret" "$probe_id" "$CERTS_DIR/ca.crt" <<'PY' || true
import hashlib, ssl, sys, urllib.parse, urllib.request
domain, secret, mid, ca_path = sys.argv[1:5]
ctx = ssl.create_default_context(cafile=ca_path)
qs = urllib.parse.urlencode({"meetingID": mid, "password": "mp"})
cs = hashlib.sha256(("end" + qs + secret).encode()).hexdigest()
urllib.request.urlopen(f"https://{domain}/bigbluebutton/api/end?{qs}&checksum={cs}", context=ctx, timeout=10).read()
PY
    echo "[bbb-ctl] $target GraphQL ready!"
}

cmd_up() {
    local target="${1:-all}"
    ensure_certs
    chmod +x "$SCRIPT_DIR/shared/initdb.sh"
    case "$target" in
        v3)
            compose_for v3 up -d
            wait_ready v3
            ;;
        v4)
            compose_for v4 up -d
            wait_ready v4
            ;;
        all)
            compose_for v3 up -d
            compose_for v4 up -d
            wait_ready v3
            wait_ready v4
            ;;
        *)
            usage >&2
            exit 1
            ;;
    esac
}

cmd_down() {
    local target="${1:-all}"
    case "$target" in
        v3) compose_for v3 down -v --remove-orphans || compose_for v3 down -v --remove-orphans ;;
        v4) compose_for v4 down -v --remove-orphans || compose_for v4 down -v --remove-orphans ;;
        all)
            compose_for v3 down -v --remove-orphans || compose_for v3 down -v --remove-orphans || true
            compose_for v4 down -v --remove-orphans || compose_for v4 down -v --remove-orphans || true
            ;;
        *)
            usage >&2
            exit 1
            ;;
    esac
}

cmd_status() {
    echo "=== BBB 3.0 (https://${BBB3_DOMAIN}) ==="
    compose_for v3 ps || true
    curl -fsS --cacert "$CERTS_DIR/ca.crt" "https://${BBB3_DOMAIN}/bigbluebutton/api" 2>/dev/null | tr '\n' ' ' || echo "(API unreachable)"
    echo ""
    echo ""
    echo "=== BBB 4.0 (https://${BBB4_DOMAIN}) ==="
    compose_for v4 ps || true
    curl -fsS --cacert "$CERTS_DIR/ca.crt" "https://${BBB4_DOMAIN}/bigbluebutton/api" 2>/dev/null | tr '\n' ' ' || echo "(API unreachable)"
    echo ""
}

cmd_create_join() {
    local target="${1:?Missing target (v3|v4)}"
    local meeting_id="${2:?Missing meeting-id}"
    local full_name="${3:?Missing user full name}"
    local role="${4:-MODERATOR}"

    local domain secret
    if [[ "$target" == "v3" ]]; then
        domain="$BBB3_DOMAIN"
        secret="$BBB3_SECRET"
    elif [[ "$target" == "v4" ]]; then
        domain="$BBB4_DOMAIN"
        secret="$BBB4_SECRET"
    else
        echo "Unknown target: $target" >&2
        exit 1
    fi

    python3 - "$domain" "$secret" "$meeting_id" "$full_name" "$role" "$CERTS_DIR/ca.crt" "$SCRIPT_DIR/shared/default.pdf" <<'PY'
import base64, hashlib, os, sys, urllib.parse, urllib.request, ssl

domain, secret, meeting_id, full_name, role, ca_path, pdf_path = sys.argv[1:8]

def sign(call, params):
    qs = urllib.parse.urlencode(params)
    checksum = hashlib.sha256((call + qs + secret).encode()).hexdigest()
    return f"https://{domain}/bigbluebutton/api/{call}?{qs}&checksum={checksum}"

ctx = ssl.create_default_context(cafile=ca_path)

create_url = sign("create", {
    "name": meeting_id,
    "meetingID": meeting_id,
    "attendeePW": "ap",
    "moderatorPW": "mp",
    "record": "false",
    "allowStartStopRecording": "false",
    "autoStartRecording": "false",
    "muteOnStart": "false",
    "breakoutRoomsEnabled": "true",
})
xml_body = None
if os.path.exists(pdf_path):
    b64_pdf = base64.b64encode(open(pdf_path, "rb").read()).decode()
    xml_body = (
        f'<?xml version="1.0" encoding="UTF-8"?>'
        f'<modules><module name="presentation">'
        f'<document name="default.pdf">{b64_pdf}</document>'
        f'</module></modules>'
    ).encode()
req = urllib.request.Request(
    create_url,
    data=xml_body,
    headers={"Content-Type": "application/xml"} if xml_body else {},
    method="POST" if xml_body else "GET",
)
with urllib.request.urlopen(req, context=ctx, timeout=15) as resp:
    xml = resp.read().decode()
if "<returncode>SUCCESS</returncode>" not in xml:
    sys.stderr.write(f"create failed:\n{xml}\n")
    sys.exit(1)

pw = "mp" if role.upper() == "MODERATOR" else "ap"
join_url = sign("join", {
    "fullName": full_name,
    "meetingID": meeting_id,
    "password": pw,
    "role": role.upper(),
    "redirect": "true",
    "userdata-bbb_skip_check_audio": "true",
    "userdata-bbb_skip_check_audio_on_first_join": "true",
})
print(join_url)
PY
}

cmd="${1:-}"
shift || true
case "$cmd" in
    certs)
        rm -rf "$CERTS_DIR"
        ensure_certs
        ;;
    up) cmd_up "$@" ;;
    down) cmd_down "$@" ;;
    status) cmd_status ;;
    logs)
        target="${1:?Missing target (v3|v4)}"
        shift
        compose_for "$target" logs --tail=80 "$@"
        ;;
    verify)
        node "$SCRIPT_DIR/verify-webclients.mjs" "${1:-all}"
        ;;
    interop)
        node "$SCRIPT_DIR/verify-conflux-interop.mjs" "${1:-all}" "${2:-}"
        ;;
    multiparty)
        node "$SCRIPT_DIR/verify-conflux-multiparty.mjs" "${1:-all}" "${2:-}"
        ;;
    ui-live)
        node "$SCRIPT_DIR/verify-conflux-ui-live.mjs" "${1:-all}" "${2:-}"
        ;;
    capabilities)
        target="${1:-all}"
        export SSL_CERT_FILE="$CERTS_DIR/ca.crt"
        for t in v3 v4; do
            if [[ "$target" == "$t" || "$target" == "all" ]]; then
                mid="conflux-cap-${t}-$(date +%s)"
                url_a="$(cmd_create_join "$t" "$mid" "Alice Mod" MODERATOR)"
                url_b="$(cmd_create_join "$t" "$mid" "Bob Viewer" VIEWER)"
                echo "=== [CAPABILITIES ${t^^}] Running live protocol capabilities suite ==="
                CONFLUX_CAP_URL_ALICE="$url_a" CONFLUX_CAP_URL_BOB="$url_b" \
                    cargo test -p conflux-cli --test live_bbb_capabilities live_bbb_capabilities_suite -- --ignored --nocapture
            fi
        done
        ;;
    livekit)
        export SSL_CERT_FILE="$CERTS_DIR/ca.crt"
        lk_secret="${LIVEKIT_SECRET:-conflux-bbb4-livekit-secret-0123456789abcdef}"
        lk_ws="wss://${BBB4_DOMAIN}/livekit"
        echo "=== [STANDALONE LIVEKIT] Running live 3-peer core multi-party + Simulcast + ScreenAudio suite ==="
        CONFLUX_LIVE_LIVEKIT_WS="$lk_ws" CONFLUX_LIVE_LIVEKIT_KEY="bbb" CONFLUX_LIVE_LIVEKIT_SECRET="$lk_secret" \
            cargo test -p conflux-cli --test live_livekit_av -- --ignored --nocapture
        echo "=== [STANDALONE LIVEKIT GTK4 UI] Running real headless GTK4 desktop binary against live Docker LiveKit ==="
        readarray -t lk_urls < <(python3 - "$BBB4_DOMAIN" "$lk_secret" <<'PY'
import base64, hashlib, hmac, json, sys, time
domain, secret = sys.argv[1], sys.argv[2]
room = f"conflux-lk-gtk4-{int(time.time())}"
def b64u(b): return base64.urlsafe_b64encode(b).rstrip(b"=").decode()
def mint(sub, name):
    now = int(time.time())
    hdr = b64u(json.dumps({"alg": "HS256", "typ": "JWT"}).encode())
    pl = b64u(json.dumps({
        "iss": "bbb", "sub": sub, "name": name,
        "nbf": now - 30, "iat": now, "exp": now + 3600,
        "video": {"roomJoin": True, "room": room, "canPublish": True, "canSubscribe": True, "canPublishData": True},
    }).encode())
    sig = b64u(hmac.new(secret.encode(), f"{hdr}.{pl}".encode(), hashlib.sha256).digest())
    return f"{hdr}.{pl}.{sig}"
print(f"livekit://{domain}/livekit/rtc?token={mint('gtk4-user', 'Conflux GTK4')}")
print(f"wss://{domain}/livekit/rtc?access_token={mint('remote-peer', 'Remote LiveKit Peer')}")
PY
        )
        CONFLUX_LIVE_LK_URL_GTK="${lk_urls[0]}" CONFLUX_LIVE_LK_URL_PEER="${lk_urls[1]}" \
            cargo test -p conflux-ui --test ui_e2e headless_gtk4_ui_live_standalone_livekit_e2e -- --ignored --nocapture
        ;;
    test)
        target="${1:-all}"
        export SSL_CERT_FILE="$CERTS_DIR/ca.crt"
        if [[ "$target" == "v3" || "$target" == "all" ]]; then
            url="$(cmd_create_join v3 "conflux-it-v3-$(date +%s)" "Conflux Rust SFU" MODERATOR)"
            CONFLUX_LIVE_BBB_URL="$url" CONFLUX_LIVE_HOLD_SECS="${CONFLUX_LIVE_HOLD_SECS:-5}" \
                cargo test -p conflux-cli --test live_bbb_av live_bbb_30_sfu_audio_video_and_screenshare -- --ignored --nocapture
        fi
        if [[ "$target" == "v4" || "$target" == "all" ]]; then
            url="$(cmd_create_join v4 "conflux-it-v4-$(date +%s)" "Conflux Rust LK" MODERATOR)"
            CONFLUX_LIVE_BBB_URL="$url" CONFLUX_LIVE_DURATION_SECS="${CONFLUX_LIVE_DURATION_SECS:-8}" \
                cargo test -p conflux-cli --test live_bbb_av live_bbb_40_audio_and_video_rust_and_browser -- --ignored --nocapture
        fi
        ;;
    create-join) cmd_create_join "$@" ;;
    *)
        usage
        exit 1
        ;;
esac
