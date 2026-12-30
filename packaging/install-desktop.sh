#!/usr/bin/env bash
set -euo pipefail

APP_ID="org.thake.Conflux"
BIN_NAME="conflux"
BIN_DIR="${BIN_DIR:-${BINDIR:-${HOME}/.local/bin}}"
DATA_HOME="${XDG_DATA_HOME:-${HOME}/.local/share}"
APPS_DIR="${DATA_HOME}/applications"
ICON_DIR="${DATA_HOME}/icons/hicolor/scalable/apps"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
TARGET_DIR="${CARGO_TARGET_DIR:-${REPO_ROOT}/target}"

SCHEMES=(
    "x-scheme-handler/lync15"
    "x-scheme-handler/sfb"
    "x-scheme-handler/livekit"
    "x-scheme-handler/jitsi"
    "x-scheme-handler/org.jitsi.meet"
    "x-scheme-handler/matrix"
    "x-scheme-handler/element"
    "x-scheme-handler/cms"
)

if [[ "${1:-}" == "--uninstall" ]]; then
    rm -f "${BIN_DIR}/${BIN_NAME}" \
          "${APPS_DIR}/${APP_ID}.desktop" \
          "${ICON_DIR}/${APP_ID}.svg"
    command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "${APPS_DIR}" || true
    echo "Uninstalled ${APP_ID} desktop integration."
    exit 0
fi

echo "Building release binary (${BIN_NAME})..."
cargo build --release -p conflux-ui --manifest-path "${REPO_ROOT}/Cargo.toml"

mkdir -p "${BIN_DIR}" "${APPS_DIR}" "${ICON_DIR}"
install -m 755 "${TARGET_DIR}/release/${BIN_NAME}" "${BIN_DIR}/${BIN_NAME}"
install -m 644 "${SCRIPT_DIR}/${APP_ID}.svg" "${ICON_DIR}/${APP_ID}.svg"

# Safely rewrite Exec= without fragile sed delimiter interpolation (handles spaces, &, | in paths).
BIN_PATH="${BIN_DIR}/${BIN_NAME}"
ESCAPED_BIN_PATH="${BIN_PATH//\\/\\\\}"
ESCAPED_BIN_PATH="${ESCAPED_BIN_PATH//\"/\\\"}"
ESCAPED_BIN_PATH="${ESCAPED_BIN_PATH//\$/\\\$}"
ESCAPED_BIN_PATH="${ESCAPED_BIN_PATH//\`/\\\`}"
{
    while IFS= read -r line || [[ -n "${line}" ]]; do
        if [[ "${line}" == "Exec=${BIN_NAME} %u" ]]; then
            printf 'Exec="%s" %%u\n' "${ESCAPED_BIN_PATH}"
        else
            printf '%s\n' "${line}"
        fi
    done < "${SCRIPT_DIR}/${APP_ID}.desktop"
} > "${APPS_DIR}/${APP_ID}.desktop"

if command -v xdg-mime >/dev/null 2>&1; then
    for scheme in "${SCHEMES[@]}"; do
        xdg-mime default "${APP_ID}.desktop" "${scheme}"
    done
fi
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "${APPS_DIR}" || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -f -t "${DATA_HOME}/icons/hicolor" 2>/dev/null || true
fi

echo "Installed ${APP_ID}:"
echo "  Binary:  ${BIN_DIR}/${BIN_NAME}"
echo "  Desktop: ${APPS_DIR}/${APP_ID}.desktop"
echo "  Icon:    ${ICON_DIR}/${APP_ID}.svg"
echo "  Handlers registered: lync15://, sfb://, livekit://, jitsi://, matrix://, and cms://"
