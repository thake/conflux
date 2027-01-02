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
- **Conference Rooms & Smart Join:** Pre-join camera preview & always-on mic meter (with clipping alert), **Saved Rooms** with custom names and `#tags`, **Recent Rooms**, instant **Quick Search**, automatic **per-host display-name recall**, built-in **Meeting Links Help**, and auto-detected E2EE passphrase / meeting passcode prompts.
- **Studio-Grade Audio & GPU-Accelerated Video:** **DeepFilterNet3 AI Studio** noise suppression (default) + AEC3/AGC (6 dB headroom + soft-limiter & in-call clipping indicator), halo-free guided-filter background blur & virtual backgrounds, hardware-aware codec negotiation (`Auto (GPU)` / `H.264` / `VP8` / `VP9 SVC` / `AV1` in Settings; VA-API / NVENC / QSV / VideoToolbox / D3D11 with one-click disable), 360p–1080p presets, and adaptive multi-layer simulcast.
- **Flexible Layouts, Collaboration & Dual-Monitor Presenter Mode:** 6 meeting layouts (Gallery, Strip Bottom / Speaker, Strip Top, Strip Left, Strip Right / Side-by-Side, No Strip / Focus) with gallery paging across all 6 view modes, active-speaker highlighting, raised-hand video badges, **Breakout Room Templates** (emoji room names & per-protocol options), **Multi-Choice Custom Polls**, simultaneous webcam + screen share with system audio, and a **Presenter Companion** supporting both **Minimal** floating strip and **2nd Monitor** gallery modes.
- **Security & Ergonomics:** Optional **SFrame AES-128-GCM** end-to-end encryption (with HKDF ratcheting, replay protection & verified Chrome WebCrypto H.264/Opus interop), strict TLS + same-origin redirect / SSRF guards, automated `cargo-deny` supply-chain checks & untrusted wire-parser fuzzing, Live Diagnostics HUD (`Ctrl+Shift+I`), configurable keyboard shortcuts, rich harmonic notifications, GNOME-style sidebar Settings, and 8 languages (`en`, `de`, `fr`, `es`, `it`, `pt`, `nl`, `pl`).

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

| Whiteboard & Active Breakout Rooms | Breakout Templates & Attendee Assignment |
| :---: | :---: |
| ![BBB Whiteboard & Breakouts](docs/screenshots/11_bbb_whiteboard_breakouts.png) | ![Breakout Room Templates Setup](docs/screenshots/20_breakouts_templates_setup.png) |

| Live & Multi-Choice Polls | Live Diagnostics HUD (`Ctrl+Shift+I`) & E2EE |
| :---: | :---: |
| ![BBB Live Polls](docs/screenshots/12_bbb_live_polls.png) | ![Diagnostics HUD & E2EE](docs/screenshots/15_diagnostics_hud_e2ee.png) |

### Presenter Mode (Minimal Strip & 2nd-Monitor Gallery)

| Minimal Floating Strip | Expanded 2nd-Monitor Gallery |
| :---: | :---: |
| ![Presenter Minimal](docs/screenshots/13_presenter_companion.png) | ![Presenter 2nd Monitor](docs/screenshots/19_presenter_second_monitor.png) |

### Settings (GNOME-Style Sidebar Navigation)

| Audio & AI Noise Suppression | Video, Preferred Codec & GPU Acceleration |
| :---: | :---: |
| ![Settings Audio](docs/screenshots/09_settings_audio_video.png) | ![Settings Video & Codec](docs/screenshots/21_settings_video_codec.png) |

| Virtual Backgrounds & Blur | Keyboard Shortcuts |
| :---: | :---: |
| ![Settings Background](docs/screenshots/10_settings_background.png) | ![Settings Shortcuts](docs/screenshots/16_settings_shortcuts.png) |

| Notifications | Meeting Links Help |
| :---: | :---: |
| ![Settings Notifications](docs/screenshots/17_settings_notifications.png) | ![Settings Help](docs/screenshots/18_settings_help.png) |

---

## Quick Start

### Install on Linux
```bash
# Build & install stripped release binaries (`conflux` + `conflux-cli`) to ~/.local/bin
make install

# Or build & install the desktop launcher + URL handlers (sfb://, lync15://, livekit://, jitsi://, matrix://, element://, cms://)
./packaging/install-desktop.sh

# Or build a Debian / Ubuntu package
cargo deb -p conflux-ui
```

Tagged releases (`v*`) automatically publish auditable `.deb` packages (targeting Debian 13 Trixie+ / Ubuntu 24.10+ where `gstreamer1.0-gtk4` is packaged), standalone Linux `.tar.gz` archives (including `conflux` + `conflux-cli`), and `SHA256SUMS.txt` via GitHub Actions.

### Run & Verify from Source
```bash
# Run desktop app
cargo run --release -p conflux-ui

# Install fast local Git pre-commit hook & run static/unit/headless-UI checks
make install-hooks
make check-fast
make test-core
make test-ui-fast
```

For full build prerequisites (Linux, macOS, Windows), the 15-crate workspace architecture, CLI usage, and canonical `make` test/live Docker targets, see **[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)**.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE).
