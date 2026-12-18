#!/usr/bin/env bash
set -euo pipefail

APP_ID="org.thake.Conflux"
BIN_NAME="conflux"
BIN_DIR="${HOME}/.local/bin"
APPS_DIR="${HOME}/.local/share/applications"
ICON_DIR="${HOME}/.local/share/icons/hicolor/scalable/apps"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

if [[ "${1:-}" == "--uninstall" ]]; then
    rm -f "${BIN_DIR}/${BIN_NAME}" \
          "${APPS_DIR}/${APP_ID}.desktop" \
          "${ICON_DIR}/${APP_ID}.svg"
    command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "${APPS_DIR}" || true
    echo "Uninstalled ${APP_ID} desktop integration."
    exit 0
fi

# Clean up legacy pre-rename desktop files if present
rm -f "${BIN_DIR}/sfb-ui" \
      "${APPS_DIR}/org.thake.SfbLinux.desktop" \
      "${ICON_DIR}/org.thake.SfbLinux.svg"

echo "Building release binary (${BIN_NAME})..."
cargo build --release -p sfb-ui --manifest-path "${REPO_ROOT}/Cargo.toml"

mkdir -p "${BIN_DIR}" "${APPS_DIR}" "${ICON_DIR}"
install -m 755 "${REPO_ROOT}/target/release/${BIN_NAME}" "${BIN_DIR}/${BIN_NAME}"
install -m 644 "${SCRIPT_DIR}/${APP_ID}.svg" "${ICON_DIR}/${APP_ID}.svg"
sed "s|^Exec=${BIN_NAME} %u|Exec=${BIN_DIR}/${BIN_NAME} %u|" \
    "${SCRIPT_DIR}/${APP_ID}.desktop" > "${APPS_DIR}/${APP_ID}.desktop"

if command -v xdg-mime >/dev/null 2>&1; then
    xdg-mime default "${APP_ID}.desktop" x-scheme-handler/lync15
    xdg-mime default "${APP_ID}.desktop" x-scheme-handler/sfb
fi
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "${APPS_DIR}" || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -f -t "${HOME}/.local/share/icons/hicolor" 2>/dev/null || true
fi

echo "Installed ${APP_ID}:"
echo "  Binary:  ${BIN_DIR}/${BIN_NAME}"
echo "  Desktop: ${APPS_DIR}/${APP_ID}.desktop"
echo "  Icon:    ${ICON_DIR}/${APP_ID}.svg"
echo "  Handlers registered: lync15:// and sfb://"
