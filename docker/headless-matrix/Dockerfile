# Tier 1 Headless Linux DE / Display / Audio / No-GPU Portability Matrix for Conflux.
#
# Mount a pre-built `conflux` binary at `/usr/local/bin/conflux` (matching the target base
# distro's glibc, e.g. `debian:trixie-slim` in CI or `ubuntu:26.04` on Ubuntu 26.04 hosts)
# and run `/usr/local/bin/conflux-matrix-entrypoint.sh <profile>`.
#
# Profiles (Docker build `--target`):
#   - sway             : Headless wlroots Wayland compositor (`WLR_BACKENDS=headless`, 2 outputs)
#   - kwin             : Virtual KDE KWin Wayland compositor (`kwin_wayland --virtual`, Breeze icons)
#   - x11-hicolor      : Xvfb + Openbox X11 + non-Adwaita `hicolor` icons + PulseAudio null-sink
#   - minimal-nogpu-vp8: Bare Xvfb, NO VA-API/x264/AV1/Vulkan ICD, `--no-hw-accel` + Cairo fallback

ARG BASE_IMAGE=debian:trixie-slim

FROM ${BASE_IMAGE} AS base
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates \
        dbus-x11 \
        fonts-dejavu-core \
        gstreamer1.0-gtk4 \
        gstreamer1.0-plugins-base \
        gstreamer1.0-plugins-good \
        hicolor-icon-theme \
        libgtk-4-1 \
        libnice10 \
        libssl3 \
        procps \
    && rm -rf /var/lib/apt/lists/*
COPY entrypoint.sh /usr/local/bin/conflux-matrix-entrypoint.sh
RUN chmod +x /usr/local/bin/conflux-matrix-entrypoint.sh

# 1. Sway / wlroots headless dual-output Wayland compositor (tiling WM + FrameClock)
FROM base AS sway
RUN apt-get update && apt-get install -y --no-install-recommends \
        libegl1 \
        libgl1 \
        libgl1-mesa-dri \
        sway \
        xwayland \
    && rm -rf /var/lib/apt/lists/*
ENV CONFLUX_MATRIX_PROFILE=sway
ENTRYPOINT ["/usr/local/bin/conflux-matrix-entrypoint.sh", "sway"]

# 2. KDE KWin virtual Wayland compositor + Breeze icon theme
FROM base AS kwin
RUN apt-get update && apt-get install -y --no-install-recommends \
        breeze-icon-theme \
        kwin-wayland \
        libegl1 \
        libgl1 \
        libgl1-mesa-dri \
        xwayland \
    && rm -rf /var/lib/apt/lists/* \
    && cp --no-preserve=xattr /usr/bin/kwin_wayland /usr/bin/kwin_wayland.nocap \
    && mv -f /usr/bin/kwin_wayland.nocap /usr/bin/kwin_wayland \
    && chmod 0755 /usr/bin/kwin_wayland
ENV CONFLUX_MATRIX_PROFILE=kwin
ENTRYPOINT ["/usr/local/bin/conflux-matrix-entrypoint.sh", "kwin"]

# 3. X11 + Openbox WM + non-Adwaita hicolor icon theme + PulseAudio (no PipeWire)
FROM base AS x11-hicolor
RUN apt-get update && apt-get install -y --no-install-recommends \
        gstreamer1.0-pulseaudio \
        openbox \
        pulseaudio \
        pulseaudio-utils \
        x11-utils \
        xauth \
        xvfb \
    && rm -rf /var/lib/apt/lists/*
ENV CONFLUX_MATRIX_PROFILE=x11-hicolor
ENTRYPOINT ["/usr/local/bin/conflux-matrix-entrypoint.sh", "x11-hicolor"]

# 4. Minimal no-GPU / VP8-only / Cairo software renderer (no VA-API, x264, AV1, or Vulkan ICD)
FROM base AS minimal-nogpu-vp8
RUN apt-get update && apt-get install -y --no-install-recommends \
        xauth \
        xvfb \
    && rm -rf /var/lib/apt/lists/*
ENV CONFLUX_MATRIX_PROFILE=minimal-nogpu-vp8
ENTRYPOINT ["/usr/local/bin/conflux-matrix-entrypoint.sh", "minimal-nogpu-vp8"]
