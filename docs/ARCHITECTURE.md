# Conflux Architecture & Developer Guide

Technical reference for Conflux's multi-crate workspace, architectural design principles, build prerequisites, CLI tools, and automated/live verification suites.

---

## 1. Workspace Architecture

Conflux separates **protocol signaling**, **cross-platform media pipelines**, **protocol-agnostic orchestration**, and **UI rendering** into cleanly layered Rust crates:

| Crate | Responsibility |
|---|---|
| **`crates/conflux-common`** | Minimal pure-Rust shared primitives (browser UA/Client-Hints headers, `derive_http_origin`, URL query redaction, loopback/link-local SSRF & same-origin endpoint validation, room-slug validation). |
| **`crates/conflux-core`** | Protocol-agnostic traits (`MeetingProvider`, `MeetingBackend`, `ModeratorController`, `BreakoutController`, `PollController`, `WhiteboardController`), URL auto-detection registry, capability-driven feature gating, resilient outbound media pumps, and adapters for all 7 protocols (`sfb_backend`, `bbb_backend`, `livekit_backend`, `cms_backend`, `jitsi_backend`, `matrix_backend`). |
| **`crates/conflux-media`** | Cross-platform GStreamer + `str0m` WebRTC & SDES-SRTP media engine: DeepFilterNet3 AI Studio / RNNoise / WebRTC Audio DSP + AEC3/AGC, PipeWire/CoreAudio/WASAPI2 capture & playback, GPU hardware acceleration (`VA-API`, `NVENC`, `V4L2`, `VideoToolbox`, `D3D11`) with mandatory CPU fallback, 2/3-layer live simulcast + VP9 L1T3 SVC + AV1, guided-filter halo-free MediaPipe background blur & virtual backgrounds, SFrame AES-128-GCM E2EE (`ring`), TURN-UDP/TCP/TLS traversal, IronRDP screen sharing, and 48 kHz polyphonic notification synthesis. |
| **`crates/conflux-ui`** | Native GTK4 desktop client organized into focused modules: `app` (window orchestration & event loop), `prejoin_view` (Green Room, Conference Rooms browser, auto-detected passphrase/passcode), `meeting_view` (stage, dock, sidebar drawer, Diagnostics HUD), `settings_dialog` (GNOME-style sidebar Preferences + Meeting Links Help), `presenter_window` (Minimal strip + 2nd-Monitor expanded gallery), `stage` (6 layouts: Gallery, Speaker, TopStrip, StripLeft, SideBySide, Focus; multi-pin, enlarged self-view, viewport simulcast reporting), `video_paintable` (frame-rate-coalesced GDK paintable wrapper), `chat`, `presentation`, `state`, `config`, `shortcuts`, `theme`, `i18n`, `ui_helpers`, and `snapshots`. |
| **`crates/conflux-bbb`** | Pure-Rust BigBlueButton 3.0 (`bbb-webrtc-sfu`) & 4.0 (LiveKit) GraphQL/WebSocket client, waiting-room lobby, whiteboard (`tldraw` v2), breakouts, live polls, and moderation. |
| **`crates/conflux-livekit`** | Pure-Rust LiveKit Signal/Protobuf WebSocket client (`JoinResponse`, dual publisher/subscriber PeerConnections, `SubscribedQualityUpdate`, Adaptive Stream `UpdateTrackSettings`, DataChannel chat/DM/reactions). |
| **`crates/conflux-jitsi`** | Pure-Rust Jitsi Meet XMPP-over-WebSocket (RFC 7395), XEP-0045 MUC (`<destroy/>`, `@breakout.<domain>` routing & MUC presence renegotiation), XEP-0166/0339 Jingle (`source-name`, multi-stream cam+screenshare `source-add`/`source-remove`, Plan-B `SIM`/`FID` ↔ Unified Plan translation), Colibri WebSocket/SCTP constraints, Prosody lobby, MUC polls, and breakouts. |
| **`crates/conflux-matrix`** | Pure-Rust Matrix Client-Server v3 `/sync`, MSC3401 `call.member` signaling, `/.well-known/matrix/client` `msc4143` RTC focus discovery, OpenID `lk-jwt-service` LiveKit token exchange, `m.typing`, `m.reaction`, `msc4143.raise_hand`, MSC3381 live polls, and room moderation. |
| **`crates/conflux-cms`** | Pure-Rust Cisco Meeting Server Web Bridge 3 client & mock server (`/api/configuration`, `/api/join`, `/websockify/` JSON-RPC, Acano SDP normalization, Main + Extended presentation transceivers, host moderation, and expired-JWT blackout recovery). |
| **`crates/conflux-sfb`** | Pure-Rust Skype for Business Server 2019 anonymous guest client (Join Launcher parser, MsRtcOAuth, UCWA 2.0, `libnice` OC2007R2 + MRAS TURN, SDES-SRTP G.722 & `X-H264UC` gallery, `[MS-RTP]` VSR, ICE-TCP `x-data` RDP, UCWA/C3P moderation). |
| **`crates/conflux-sfb-mock`** | Local Skype for Business Server 2019 mock server for deterministic offline and UI E2E testing. |
| **`crates/conflux-cli`** | Headless CLI for probing, joining meetings, and running multi-participant prerecorded-video load/demo bots (`conflux-cli bots`) without GTK4. |
| **`fuzz/`** | Standalone `cargo-fuzz` / libFuzzer targets (`sframe_e2ee`, `sfb_wire`, `jitsi_jingle`, `cms_bbb_json`) run weekly in `.github/workflows/fuzz.yml`, mirrored by deterministic stable mutation-fuzzing tests in `crates/conflux-core/tests/parser_fuzz_smoke.rs`. |
| **`packaging/`** | Freedesktop `.desktop` entry, SVG icon, `install-desktop.sh`, and `cargo-deb` packaging metadata. |

---

## 2. Core Architectural Principles

Real-time multi-protocol desktop conferencing apps live at the intersection of **hard real-time media**, **unreliable networks**, **heterogeneous signaling protocols**, and **single-threaded GUI event loops**. Conflux is structured around these principles:

1. **Strict Signaling / Media / UI Decoupling (Hexagonal / Ports & Adapters):** Protocol crates (`conflux-bbb`, `conflux-jitsi`, `conflux-matrix`, `conflux-cms`, `conflux-sfb`, `conflux-livekit`) are pure Rust with zero GTK4 or GStreamer dependencies. `conflux-core` adapts them behind capability-driven traits so the UI renders controls strictly from `Capabilities` rather than protocol `if/else` branches.
2. **Protocol-Independent Media & Effects Pipeline:** Audio DSP (DeepFilterNet3, RNNoise, AEC3, AGC), halo-free background blur, GPU acceleration, simulcast encoding, screen-share audio, and SFrame E2EE live once in `conflux-media` so every protocol inherits every media improvement automatically.
3. **Never Block the UI Main Thread:** All network I/O, DNS/STUN/TURN probing, SDP negotiation, and media pipelines run off the GTK main loop on Tokio / GStreamer threads, communicating exclusively via bounded `async_channel` messages with latest-frame coalescing so rapid video or whiteboard updates never stall input.
4. **Generation-Gated Async Lifecycle & Idempotent Teardown:** Every call session increments a monotonic `session_gen`, leave/join tasks are serialized, `leave()` is idempotent, and Drop guards abort background tasks and stop pipelines — eliminating leave-then-join races, ghost participants, and GObject/Arc reference cycles.
5. **Graceful Degradation & Transparent Recovery:** Hardware GPU encoders fall back transparently to CPU (`--no-hw-accel` or runtime toggle); network drops trigger bounded exponential backoff with in-place WebRTC rebuild (`ResilientOutboundPump`); congestion scales bitrate, simulcast layers, and resolution smoothly and recovers automatically.
6. **Zero-Trust Security, Privacy & Slim Release Binaries:** Secrets/passcodes/JWTs are redacted from logs and persisted history; `reqwest` HTTP clients enforce same-origin redirect policies and SSRF endpoint guards; SRTP/SRTCP loopback `udpsrc` bridges bind strictly to `127.0.0.1`; optional SFrame E2EE authenticates every frame with monotonic replay protection and separated TX/RX key rings; direct date/time handling uses `jiff` (zero direct `chrono` dependencies); `tokio` uses explicit minimal features; release `conflux` binaries compile out all internal test/snapshot harnesses (`#[cfg(any(debug_assertions, feature = "test-harness"))]`), enable thin LTO + symbol stripping, and ship with zero local call recording anywhere in the codebase.

---

## 3. Build Prerequisites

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
`conflux-media` automatically selects CoreAudio (`osxaudiosrc`/`osxaudiosink`) and AVFoundation (`avfvideosrc`, including `capture-screen=true`):
```bash
brew install pkg-config gtk4 libnice gstreamer
```

### Windows (MSYS2 / UCRT64)
`conflux-media` automatically selects WASAPI2 (`wasapi2src`/`wasapi2sink`), MediaFoundation (`mfvideosrc`), and Direct3D11 (`d3d11screencapturesrc`):
```bash
pacman -S mingw-w64-ucrt-x86_64-{pkgconf,gtk4,libnice,gstreamer,gst-plugins-base,gst-plugins-good,gst-plugins-bad,gst-libav,gst-plugin-gtk}
```

---

## 4. Development, CLI & Testing Commands

### Static Analysis, Fuzzing & Automated Workspace Tests
```bash
make check          # file-size ratchet, rustfmt, clippy (-D warnings), all 6 protocol feature-flag checks
make privacy-scan   # forbidden domain/secret & no-local-recorder policy scan
make fuzz-smoke     # 12,000+ deterministic mutations across SFrame, SfB, Jitsi, CMS, BBB, LiveKit & Matrix parsers
make test-all       # full check + headless workspace tests (`ui_e2e`, `atspi_smoke`, `ui_snapshots`, `resilience_faults`)
```

### Headless CLI Usage
```bash
# Probe a meeting URL without launching GTK4
cargo run -p conflux-cli -- probe "https://meet.example.com/alice.organizer/MEETINGID"

# Run the local SfB mock server + connect via CLI or GTK4
cargo run -p conflux-sfb-mock
cargo run -p conflux-cli -- join "http://127.0.0.1:8443/alice.organizer/MOCK1234" --name "Felix Wagner"
```

### Local Docker Live Integration Suites
See [docs/TEST_MATRIX.md](docs/TEST_MATRIX.md) for the complete matrix and proof mapping:
```bash
make verify-live PROTO=bbb3
make verify-live PROTO=bbb4
make verify-live PROTO=livekit
make verify-live PROTO=jitsi
make verify-live PROTO=matrix
```

### Regenerating UI Screenshots
All 19 screenshots in `docs/screenshots/` are generated deterministically by the headless GTK4 snapshot test:
```bash
CONFLUX_UI_SNAPSHOT_DIR="$PWD/docs/screenshots" cargo test -p conflux-ui --test ui_snapshots
```
