#!/usr/bin/env bash
set -euo pipefail

# Runs Conflux's Tier 1 Headless Linux Portability Matrix locally or in CI.
# Usage: ./docker/headless-matrix/run.sh [all|sway|kwin|x11-hicolor|minimal-nogpu-vp8]

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
MATRIX_DIR="$ROOT_DIR/docker/headless-matrix"
TARGET_PROFILE="${1:-all}"

if command -v docker >/dev/null 2>&1; then
    CONTAINER_BIN="docker"
elif command -v podman >/dev/null 2>&1; then
    CONTAINER_BIN="podman"
else
    echo "ERROR: Neither docker nor podman found in PATH" >&2
    exit 1
fi

# Match container base image to host glibc when running locally so the locally-built
# `target/debug/conflux` mounts directly without rebuilding Rust inside the container.
if [[ -n "${CONFLUX_MATRIX_BASE_IMAGE:-}" ]]; then
    BASE_IMAGE="$CONFLUX_MATRIX_BASE_IMAGE"
elif [[ -f /etc/os-release ]] && grep -q '^ID=ubuntu' /etc/os-release && grep -q '^VERSION_ID="26\.04"' /etc/os-release; then
    BASE_IMAGE="ubuntu:26.04"
elif [[ -f /etc/os-release ]] && grep -q '^ID=ubuntu' /etc/os-release && grep -q '^VERSION_ID="24\.04"' /etc/os-release; then
    BASE_IMAGE="ubuntu:24.04"
else
    BASE_IMAGE="debian:trixie-slim"
fi

if [[ -n "${CONFLUX_BIN:-}" ]]; then
    if [[ ! -x "$CONFLUX_BIN" ]]; then
        echo "ERROR: CONFLUX_BIN is not executable: $CONFLUX_BIN" >&2
        exit 1
    fi
else
    CONFLUX_BIN="$ROOT_DIR/${CARGO_TARGET_DIR:-target}/debug/conflux"
    echo "[matrix] Ensuring debug conflux binary is up to date at $CONFLUX_BIN ..."
    (cd "$ROOT_DIR" && CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" cargo build -p conflux-ui --bin conflux)
fi

if [[ "$TARGET_PROFILE" == "all" ]]; then
    PROFILES=(sway kwin x11-hicolor minimal-nogpu-vp8)
else
    PROFILES=("$TARGET_PROFILE")
fi

echo "[matrix] Container runtime: $CONTAINER_BIN | Base image: $BASE_IMAGE | Binary: $CONFLUX_BIN"

for profile in "${PROFILES[@]}"; do
    TAG="conflux-headless-matrix:${profile}"
    echo ""
    echo "[matrix] Building image ${TAG} (base=${BASE_IMAGE}) ..."
    "$CONTAINER_BIN" build \
        --build-arg "BASE_IMAGE=${BASE_IMAGE}" \
        --target "$profile" \
        -t "$TAG" \
        "$MATRIX_DIR"

    echo "[matrix] Running profile ${profile} ..."
    "$CONTAINER_BIN" run --rm \
        -v "${CONFLUX_BIN}:/usr/local/bin/conflux:ro" \
        "$TAG"
done

echo ""
echo "[matrix] All requested Tier 1 headless matrix profiles PASSED: ${PROFILES[*]}"
