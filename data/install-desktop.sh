#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN_DIR="${HOME}/.local/bin"
APP_DIR="${HOME}/.local/share/applications"

echo "Building release sfb-ui..."
cargo build --release --manifest-path "${ROOT_DIR}/Cargo.toml" -p sfb-ui

mkdir -p "${BIN_DIR}" "${APP_DIR}"
install -m 755 "${ROOT_DIR}/target/release/sfb-ui" "${BIN_DIR}/sfb-ui"
install -m 644 "${ROOT_DIR}/data/org.thake.SfbLinux.desktop" "${APP_DIR}/org.thake.SfbLinux.desktop"

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "${APP_DIR}" || true
fi

if command -v xdg-mime >/dev/null 2>&1; then
    for scheme in lync15 lync15classic lync conf; do
        xdg-mime default org.thake.SfbLinux.desktop "x-scheme-handler/${scheme}" || true
    done
fi

echo "Installed ${BIN_DIR}/sfb-ui and registered lync15:// URL handler."
