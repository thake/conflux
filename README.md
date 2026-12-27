# Conflux

**Native, fast, privacy-respecting video conferencing for Linux** — built in Rust + GTK4. Join meetings across **7 conferencing platforms** from one lightweight desktop app, with zero browser tabs, zero Electron overhead, and zero local recording.

## Supported Platforms

Conflux automatically detects the right protocol from any meeting link you paste:

- **BigBlueButton 3.0 & 4.0** (SFU & LiveKit — interactive whiteboard, breakout rooms, live polls, moderation)
- **Jitsi Meet** (simulcast video, simultaneous camera + screen share, lobby, polls, breakouts, E2EE)
- **MatrixRTC / Element Call** (LiveKit SFU, Matrix chat, reactions, raise hand, polls, E2EE)
- **Cisco Meeting Server (Web Bridge 3)** (`/invited.sf` & `/meeting/<id>`, automatic passcode prompt, host moderation)
- **Skype for Business Server 2019** (anonymous guest join, gallery video, RDP screen sharing, moderation)
- **LiveKit Meet** (standalone rooms, 3-layer simulcast, private DMs, reactions, E2EE)

> Looking for exact per-protocol capability and test proof? See [docs/TEST_MATRIX.md](docs/TEST_MATRIX.md).
> Looking for crate layout, build dependencies, CLI tools, or Docker test stacks? See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

---

## Key Features

- **Distraction-Free Dark Interface:** Unified stepped dark theme across every screen (with **Light** and **System + Dark Calls** options in Settings) and automatic screen-sleep/suspend inhibition during active calls.
- **Conference Rooms & Smart Join:** Pre-join camera & mic check, **Saved Rooms** with custom names and `#tags`, **Recent Rooms**, instant **Quick Search**, automatic **per-host display-name recall**, built-in **Meeting Links Help**, and auto-detected E2EE passphrase / meeting passcode prompts.
- **Studio-Grade Audio & Video:** **DeepFilterNet3 AI Studio** noise suppression (default) + AEC3/AGC, halo-free guided-filter background blur & virtual backgrounds, GPU hardware acceleration (VA-API / NVENC / VideoToolbox / D3D11 with one-click disable), 360p–1080p presets, and adaptive simulcast.
- **Flexible Layouts & Dual-Monitor Presenter Mode:** 5 meeting layouts (Gallery, Speaker, Gallery at Top, Side-by-Side, Focus), multi-pin spotlight, dual-monitor screen pop-out, simultaneous webcam + screen share with system audio, and a **Presenter Companion** supporting both **Minimal** floating strip and **2nd Monitor** gallery modes.
- **Security & Ergonomics:** Optional **SFrame AES-128-GCM** end-to-end encryption (with HKDF ratcheting & replay protection), strict TLS + same-origin redirect / SSRF guards, automated `cargo-deny` supply-chain checks & untrusted wire-parser fuzzing, Live Diagnostics HUD (`Ctrl+Shift+I`), configurable keyboard shortcuts, rich harmonic notifications, GNOME-style sidebar Settings, and 8 languages (`en`, `de`, `fr`, `es`, `it`, `pt`, `nl`, `pl`).

---

## Screenshots

### Pre-Join, Conference Rooms & Meeting Links Help

| Pre-Join ("Green Room" & Rooms Browser) | Save Conference Room Dialog |
| :---: | :---: |
| ![Join Screen](docs/screenshots/01_join_screen.png) | ![Save Room Dialog](docs/screenshots/14_save_room_dialog.png) |

| Meeting Links Help (Per Platform) | Lobby Waiting Screen |
| :---: | :---: |
| ![Meeting Links Help](docs/screenshots/18_settings_help.png) | ![Lobby Screen](docs/screenshots/02_lobby_screen.png) |

### Meeting Views & Collaboration

| Gallery (Grid) | Speaker (Stage + Filmstrip) |
| :---: | :---: |
| ![Gallery View](docs/screenshots/03_meeting_gallery.png) | ![Speaker View](docs/screenshots/04_meeting_speaker.png) |

| Gallery at Top (Webcam Focus) | Side-by-Side (Screen Share + Strip) |
| :---: | :---: |
| ![Gallery at Top](docs/screenshots/05_meeting_top_strip.png) | ![Side-by-Side View](docs/screenshots/06_meeting_side_by_side.png) |

| Focus Mode (Full Stage) | Participants & Moderator Controls |
| :---: | :---: |
| ![Focus Mode](docs/screenshots/07_meeting_focus.png) | ![People List](docs/screenshots/08_meeting_people.png) |

| Whiteboard & Breakout Rooms | Live Polls |
| :---: | :---: |
| ![BBB Whiteboard & Breakouts](docs/screenshots/11_bbb_whiteboard_breakouts.png) | ![BBB Live Polls](docs/screenshots/12_bbb_live_polls.png) |

| Live Diagnostics HUD (`Ctrl+Shift+I`) & E2EE | |
| :---: | :---: |
| ![Diagnostics HUD & E2EE](docs/screenshots/15_diagnostics_hud_e2ee.png) | |

### Presenter Mode (Minimal Strip & 2nd-Monitor Gallery)

| Minimal Floating Strip | Expanded 2nd-Monitor Gallery |
| :---: | :---: |
| ![Presenter Minimal](docs/screenshots/13_presenter_companion.png) | ![Presenter 2nd Monitor](docs/screenshots/19_presenter_second_monitor.png) |

### Settings (GNOME-Style Sidebar Navigation)

| Audio Settings | Virtual Backgrounds & Blur |
| :---: | :---: |
| ![Settings Audio](docs/screenshots/09_settings_audio_video.png) | ![Settings Background](docs/screenshots/10_settings_background.png) |

| Keyboard Shortcuts | Notifications |
| :---: | :---: |
| ![Settings Shortcuts](docs/screenshots/16_settings_shortcuts.png) | ![Settings Notifications](docs/screenshots/17_settings_notifications.png) |

---

## Quick Start

### Install on Linux
```bash
# Build & install stripped release binaries (`conflux` + `conflux-cli`) to ~/.local/bin
make install

# Or build & install the desktop launcher + URL handlers (sfb://, lync15://, livekit://)
./packaging/install-desktop.sh

# Or build a Debian / Ubuntu package
cargo deb -p conflux-ui
```

Tagged releases (`v*`) automatically publish auditable `.deb` packages, standalone Linux `.tar.gz` archives (including `conflux` + `conflux-cli`), and `SHA256SUMS.txt` via GitHub Actions.

### Run from Source
```bash
cargo run --release -p conflux-ui
```

For full build prerequisites (Linux, macOS, Windows), workspace architecture, CLI usage, and local Docker integration test suites, see **[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)**.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE).
