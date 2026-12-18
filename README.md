# Conflux (Rust + GTK4)

Native multi-protocol video conferencing client for Linux (with cross-platform macOS/Windows media backends) — currently supporting **Skype for Business Server 2019** anonymous `https://meet.<domain>/...` meetings without a VM or Wine, architected for additional conferencing backends.

## UI Overview

`conflux` (`crates/conflux-ui`) is a native GTK4 desktop application styled around a dark, distraction-free meeting stage with a pre-join "Green Room", 5 switchable layouts, multi-pin spotlight, dual-monitor screen share pop-out, AI background blur & virtual backgrounds, and an icon-first control dock.

### Pre-Join "Green Room" & Lobby

Verify your camera and microphone before entering, or wait cleanly in the lobby until admitted.

| Pre-Join ("Green Room") | Lobby Waiting Screen |
| :---: | :---: |
| ![Join Screen](docs/screenshots/01_join_screen.png) | ![Lobby Screen](docs/screenshots/02_lobby_screen.png) |

### Meeting Layouts & View Modes

Switch layouts at any time from the HeaderBar **View** menu (`F11` toggles fullscreen presentation mode):

- **Gallery (Grid)** — Balanced multi-column grid of active video feeds and colored circular avatar cards for audio-only attendees (with a **Hide Non-Video Participants** toggle).
- **Speaker (Stage + Filmstrip)** — Active speaker or pinned spotlight on the main stage with a horizontal participant strip below.
- **Gallery at Top (Webcam Focus)** — Moves the horizontal participant strip to the top edge so eye gaze stays closer to a top-mounted webcam.
- **Side-by-Side (Resizable)** — Automatically activates when viewing a remote screen share, pairing the shared screen with a vertical participant strip separated by a draggable divider.
- **Focus (Full Stage)** — Distraction-free full-stage content or speaker view.
- **Additional View Controls:** Click any video tile to **Multi-Pin** (up to 4 spotlight tiles), **Pop Out Shared Screen** into a second window for dual-monitor setups, **Hide Self-View**, and toggle the tabbed **Chat / People** drawer.

| Gallery (Grid) | Speaker (Stage + Filmstrip) |
| :---: | :---: |
| ![Gallery View](docs/screenshots/03_meeting_gallery.png) | ![Speaker View](docs/screenshots/04_meeting_speaker.png) |

| Gallery at Top (Webcam Focus) | Side-by-Side (Screen Share + Resizable Strip) |
| :---: | :---: |
| ![Gallery at Top](docs/screenshots/05_meeting_top_strip.png) | ![Side-by-Side View](docs/screenshots/06_meeting_side_by_side.png) |

| Focus Mode (Full Stage, Sidebar Hidden) | People List Drawer (Collapsible) |
| :---: | :---: |
| ![Focus Mode](docs/screenshots/07_meeting_focus.png) | ![People List](docs/screenshots/08_meeting_people.png) |

### Controls & Header Bar

- **HeaderBar:** Device picker popover (Microphone, Speaker, Camera, and local video test), **View** layout menu (shown only during active meetings), and a live call duration pill (`MM:SS`) with connection/ICE diagnostics on hover.
- **Floating Transparent Control Dock:** Translucent glass controls overlaid at the bottom-center of the stage (auto-hiding after 4 seconds of pointer inactivity) for **Mic**, **Audio (Speaker mute)**, **Camera**, **Share Screen** (Wayland `xdg-desktop-portal`), **Chat / People** drawer toggle (with unread count badge), and **Leave**.
- **Collapsible Right Sidebar:** Switch between **Chat** (message bubbles + timestamps) and **People** (colored avatar list + roles), or hide the right panel completely via its `×` close button, the floating **Chat** dock button, or **View → Show People & Chat**.
- **Clean Disconnect:** Closing the window or sending `SIGINT`/`SIGTERM` cleanly leaves the UCWA conference so no ghost participants remain.

> **Updating Screenshots:** All screenshots in `docs/screenshots/` are generated deterministically by the GTK4 snapshot integration test:
> ```bash
> CONFLUX_UI_SNAPSHOT_DIR=docs/screenshots cargo test -p conflux-ui --test ui_snapshots
> ```

---

## Workspace Architecture

- **`crates/conflux-sfb`** — Pure-Rust Skype for Business anonymous meeting backend:
  - `meet.`, `lync15:`, `lync:`, and `conf:` URL parsing & `?sl=1` normalization
  - Skype for Business Server 2019 Join Launcher HTML / `escapedXML` parser
  - UCWA 2.0 anonymous session creation, long-polling event channel, lobby state machine, roster & `participantVideo` MSI discovery, bidirectional meeting chat
  - `libnice` (`OC2007R2`) + MRAS TURN + SDES-SRTP negotiation (4-channel multiplexed `[MS-SDPEXT]` Gallery View + `[MS-RTP]` VSR) and ICE-TCP/SRTP `x-data` framing for RDP application sharing
- **`crates/conflux-media`** — Cross-platform media engine:
  - GStreamer + PipeWire/CoreAudio/WASAPI2 full-duplex encrypted G.722 audio
  - Bidirectional `X-H264UC` video with multi-SSRC `rtpssrcdemux` → `gtk4paintablesink` + embedded MediaPipe Selfie Segmentation (`tract-onnx`) AI background blur & virtual backgrounds
  - Pure-Rust `ironrdp` inbound RDP screen share viewer and outbound 16bpp RGB565 Interleaved RLE screen sharer
- **`crates/conflux-core`** — Headless call & media-signaling orchestrator shared by `conflux-ui` and `conflux-cli` (A/V ICE/SDP negotiation, `[MS-RTP]` VSR loop, and ICE-TCP `x-data` RDP sessions)
- **`crates/conflux-ui`** — Native GTK4 desktop application (`conflux` binary: `app`, `prejoin_view`, `meeting_view`, `stage`, `chat`, `state`, `theme`, `config`)
- **`crates/conflux-cli`** — Headless CLI for probing real `meet.` URLs (`probe`) and joining meetings (`join`) with audio/video/screen-share flags
- **`crates/conflux-sfb-mock`** — Local Skype for Business Server 2019 mock for offline development and end-to-end tests
- **`packaging/`** — Freedesktop `.desktop` entry, SVG icon, and user-local installer (`packaging/install-desktop.sh`) registering `lync15://` and `sfb://` URL handlers (plus `cargo-deb` metadata in `crates/conflux-ui/Cargo.toml`)

## Prerequisites

### Linux (Ubuntu / Debian)
```bash
sudo apt install -y \
  pkg-config \
  libgtk-4-dev \
  libgstreamer1.0-dev \
  libgstreamer-plugins-base1.0-dev \
  gstreamer1.0-plugins-bad \
  gstreamer1.0-libav \
  gstreamer1.0-gtk4 \
  gstreamer1.0-pipewire \
  libnice-dev
```

### macOS (Homebrew)
`conflux-media` automatically selects CoreAudio (`osxaudiosrc`/`osxaudiosink`) and AVFoundation (`avfvideosrc`, including `capture-screen=true`) on macOS, and `conflux-ui` uses native `directories` config paths and `gio::Notification`:
```bash
brew install pkg-config gtk4 libnice gstreamer
```

### Windows (MSYS2 / UCRT64)
`conflux-media` automatically selects WASAPI2 (`wasapi2src`/`wasapi2sink`), MediaFoundation (`mfvideosrc`), and Direct3D11 (`d3d11screencapturesrc`) on Windows:
```bash
pacman -S mingw-w64-ucrt-x86_64-{pkgconf,gtk4,libnice,gstreamer,gst-plugins-base,gst-plugins-good,gst-plugins-bad,gst-libav,gst-plugin-gtk}
```

## Quick Start

### 1. Run Unit, E2E & UI Snapshot Tests
```bash
cargo test --workspace
```

### 2. Probe a Real Skype for Business Server
```bash
cargo run -p conflux-cli -- probe "https://meet.example.com/alice.organizer/MEETINGID"
```

### 3. Run the Local Mock Server + Native GTK4 App
Terminal 1:
```bash
cargo run -p conflux-sfb-mock
```

Terminal 2 (GTK4 desktop app):
```bash
cargo run -p conflux-ui -- "http://127.0.0.1:8443/alice.organizer/MOCK1234"
```

Or test via CLI without GTK4:
```bash
cargo run -p conflux-cli -- join "http://127.0.0.1:8443/alice.organizer/MOCK1234" --name "Felix Wagner"
```

### 4. Install Desktop Launcher & URL Handlers (`lync15://`, `sfb://`)
```bash
./packaging/install-desktop.sh
# To uninstall:
./packaging/install-desktop.sh --uninstall
```

Or build a Debian/Ubuntu `.deb` package with [`cargo-deb`](https://github.com/kornelski/cargo-deb):
```bash
cargo deb -p conflux-ui
```

## Roadmap
- [x] Stage 1: SfB 2019 Join Launcher parser, UCWA anonymous join, lobby, chat, mock server, CLI, GTK4 shell + GStreamer `gtk4paintablesink` + Wayland ScreenCast (`ashpd`)
- [x] Stage 2: Real SfB 2019 `ReachClient` / `WebTicket` anonymous auth verified against live meetings
- [x] Stage 3: Full `MS-ICE2` (`libnice` `OC2007R2`) + `MRAS` TURN + `SDES-SRTP` audio (`G.722`) & multi-stream Gallery video (`X-H264UC` + `[MS-RTP]` VSR)
- [x] Stage 4: Inbound & outbound Wayland RDP screen sharing (`[MS-CONFAS]` / `ironrdp` + 16bpp RGB565 Interleaved RLE)
- [x] Stage 5: Modern GTK4 UI with Pre-Join Green Room, 5 layouts, multi-pin spotlight, dual-monitor pop-out, fullscreen mode, and automated UI snapshot tests
