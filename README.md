# Conflux (Rust + GTK4)

Native multi-protocol video conferencing client for Linux (with cross-platform macOS/Windows media backends) supporting **BigBlueButton 3.0+ (`bbb-webrtc-sfu`)**, **BigBlueButton 4.0+ (LiveKit)**, **Standalone LiveKit**, **Cisco Meeting Server (Web Bridge 3)**, **Jitsi Meet (XMPP/Jingle/JVB)**, **MatrixRTC / Element Call**, and **Skype for Business Server 2019** (`https://meet.<domain>/...`) natively without a browser, VM, or Wine.

> **Feature Support & End-to-End Test Matrix:** See [docs/TEST_MATRIX.md](docs/TEST_MATRIX.md) for the complete 7-protocol feature, quality-scaling, live interop, and fault-resilience verification matrix (every supported feature backed by automated and/or live Docker E2E tests).

## UI Overview

`conflux` (`crates/conflux-ui`) is a native GTK4 desktop application styled around a dark, distraction-free meeting stage with a pre-join "Green Room", saved & recent rooms with `#tag` quick search and per-host display-name recall, SFrame AES-128-GCM end-to-end encryption, a toggleable Live Diagnostics HUD (`Ctrl+Shift+I`), 5 switchable layouts, multi-pin spotlight, dual-monitor screen share pop-out, AI background blur & virtual backgrounds, DeepFilterNet3 AI Studio audio DSP, and an icon-first control dock.

### Pre-Join "Green Room", Saved Rooms & Lobby

Verify your camera (with live blur/virtual background preview) and microphone level meter before entering, pick from **Saved Rooms** (custom names + clickable `#tags`) or **Recent Rooms** via the **Quick Search** box with automatic **per-host display-name recall**, optionally set an **E2EE room passphrase**, or wait cleanly in the lobby until admitted.

| Pre-Join ("Green Room" & Rooms Browser) | Save Conference Room Dialog |
| :---: | :---: |
| ![Join Screen](docs/screenshots/01_join_screen.png) | ![Save Room Dialog](docs/screenshots/14_save_room_dialog.png) |

| Lobby Waiting Screen | Live Diagnostics HUD (`Ctrl+Shift+I`) & E2EE Padlock |
| :---: | :---: |
| ![Lobby Screen](docs/screenshots/02_lobby_screen.png) | ![Diagnostics HUD & E2EE](docs/screenshots/15_diagnostics_hud_e2ee.png) |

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

### Settings Dialog (Audio & Video, Virtual Backgrounds, Shortcuts & Notifications)

Configure audio/video devices (with DeepFilterNet3 AI Studio noise suppression, GPU acceleration toggle, outbound camera resolution & simulcast, live mic meter, and rich harmonic speaker chime), real-time AI background blur / virtual backgrounds, breakout defaults, industry-standard configurable keyboard shortcuts, and per-event sound & desktop notifications from the dedicated **Settings** dialog.

| Settings — Audio & Video | Settings — Virtual Background & Blur |
| :---: | :---: |
| ![Settings Audio & Video](docs/screenshots/09_settings_audio_video.png) | ![Settings Background](docs/screenshots/10_settings_background.png) |

| Settings — Keyboard Shortcuts | Settings — Sound & Desktop Notifications |
| :---: | :---: |
| ![Settings Shortcuts](docs/screenshots/16_settings_shortcuts.png) | ![Settings Notifications](docs/screenshots/17_settings_notifications.png) |

### Protocol Collaboration (Interactive Whiteboard, Breakouts, Live Polls & Moderation)

Capability-driven controls automatically appear based on the connected protocol (BigBlueButton 3.0/4.0, Jitsi Meet, MatrixRTC / Element Call, LiveKit, CMS, SfB): interactive `tldraw` whiteboard presentation & drawing bar, **Breakout Rooms** with live countdowns and **Return to Lobby**, **Raise Hand** & **Quick Reactions**, **Private 1:1 Chat**, **Moderator Controls**, and **Live Polls**.

| Whiteboard & Breakouts Drawer | Live Polls Drawer |
| :---: | :---: |
| ![BBB Whiteboard & Breakouts](docs/screenshots/11_bbb_whiteboard_breakouts.png) | ![BBB Live Polls](docs/screenshots/12_bbb_live_polls.png) |

### Presenter Mode (Simultaneous Webcam + Screen Share & Presenter Companion)

Conflux keeps your webcam live while sharing your screen across **all 7 protocols** (including dedicated or mixed **Screen Share Audio** that keeps playing even while your microphone is muted), and opens a compact dark **Presenter Companion** window (`Strip` or `Speaker` mode) showing live remote participant camera feeds alongside quick **Mic**, **Camera**, **Screen Audio**, **Unread Chat**, and **Stop Sharing** controls.

![Presenter Companion Window](docs/screenshots/13_presenter_companion.png)

### Controls & Header Bar

- **HeaderBar:** Settings dialog button, **View** layout menu (including **Network & Media Stats `Ctrl+Shift+I`**), compact protocol & transport badge (e.g. `BBB v4.0.3 · LiveKit` or `MatrixRTC · LiveKit`), emerald **`🔒 E2EE · AES-128-GCM`** padlock badge when end-to-end encryption is active, breakout room countdown pill (when in a breakout), and a live call duration pill (`MM:SS`) with connection/ICE/E2EE stats on click.
- **Floating Round Control Dock:** Translucent glass controls overlaid at the bottom-center of the stage (auto-hiding after 4 seconds of pointer inactivity) for **Return to Lobby** (when inside a breakout room), **Mic**, **Camera**, **Share Screen** (Wayland `xdg-desktop-portal`), **Raise Hand** & **Quick Reactions** (when supported), **Chat** drawer toggle (with unread count badge), **More (`⋮`)** menu (Audio mute, Presenter View, People, Breakouts, Polls), and **Leave**.
- **Stage Overlay:** Top-right icon-only **Fullscreen** toggle (`F11`) and toggleable top-left translucent **Diagnostics HUD** (`Ctrl+Shift+I`).
- **Clean Disconnect:** Closing the window or sending `SIGINT`/`SIGTERM` cleanly leaves the conference (including LiveKit `LeaveRequest`, MatrixRTC `call.member` clear, Jitsi MUC leave, and SFU `stop`) so no ghost participants remain.

> **Updating Screenshots:** All 17 screenshots in `docs/screenshots/` are generated deterministically by the headless GTK4 snapshot test:
> ```bash
> CONFLUX_UI_SNAPSHOT_DIR="$PWD/docs/screenshots" cargo test -p conflux-ui --test ui_snapshots
> ```

---

## Workspace Architecture

- **`crates/conflux-cms`** — Pure-Rust Cisco Meeting Server (Web Bridge 3) protocol client & local mock server:
  - URL parsing for `/invited.sf?id=...&secret=...`, `/<locale>/meeting/<id>?passcode=...`, `/meeting/<id>`, SIP URIs, and `cms://`
  - REST join (`GET /api/configuration`, `POST /api/join`) and HTTP-over-WebSocket (`/websockify/`) JSON-RPC signaling
  - Unified Plan 3-transceiver WebRTC negotiation (Main audio/camera + Extended presentation), Acano SDP normalization, RFC 5389 STUN `srflx` gathering, roster, lobby waiting, public chat, and raise/lower hand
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
  libssl-dev \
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
