# Conflux Architecture & Developer Guide

Technical reference for Conflux's multi-crate workspace, architectural design principles, build prerequisites, CLI tools, and automated/live verification suites.

---

## 1. Workspace Architecture (15-Crate Inverted DAG)

Conflux separates **pure shared/RTC primitives**, **capability-driven core contracts**, **GPU/AI effects & GStreamer media**, **protocol signaling + adapters**, and **protocol-blind UI/CLI composition roots** into a 15-crate inverted dependency DAG. Composition roots depend downward on protocol crates (behind optional `protocol-*` Cargo features), protocol crates depend downward on pure `conflux-core` + `conflux-rtc`, and shared core/media crates carry zero protocol-crate dependencies:

| Crate | Responsibility & Hard Boundary |
|---|---|
| **`crates/conflux-common`** | Minimal pure-Rust shared primitives: desktop Chrome UA / Client-Hints headers, `derive_http_origin`, URL secret redaction (`redact_url_query` / `redact_url_secrets`), loopback/link-local SSRF & same-origin endpoint validation, room-slug validation, and optional WS/net proxy & local interface helpers. |
| **`crates/conflux-rtc`** | Pure-Rust `str0m` WebRTC engine, RFC 5766/8656 TURN-UDP/TCP/TLS traversal, SFrame AES-128-GCM E2EE (`ring`), 2/3-layer simulcast plans, adaptive bitrate/quality (`AdaptiveVideoQuality`), codec negotiation policy, and global `--no-hw-accel` state — **zero** GStreamer, `wgpu`, `ironrdp`, GTK4, or protocol-specific dependencies. |
| **`crates/conflux-core`** | Pure protocol-agnostic contracts (`MeetingProvider`, `MeetingBackend`, `Capabilities`, `ConferenceEvent`, `MeetingCommand`, `ConferenceMediaBridge`, `ProtocolRegistry`, `ModeratorController`, `BreakoutController`, `PollController`, `PresentationViewer`, `WhiteboardController`, `SlideImageBytes`) and generic `resilience` helpers (`ResilientOutboundPump`). Depends **only** on `conflux-common` + `conflux-rtc`, with **zero** protocol-crate, GStreamer, `wgpu`, `ironrdp`, or GTK4 dependencies. |
| **`crates/conflux-effects`** | Local AI portrait segmentation (`tract-onnx` / `tract-wgpu`), `wgpu`/Vulkan compute shaders for chroma-aware edge refinement, halo-free guided-filter background blur, and virtual background compositing (with automatic CPU fallback), animated presets, and looping video backgrounds. |
| **`crates/conflux-media`** | Protocol-blind GStreamer audio/video capture & encode/decode, GPU hardware acceleration probing & fallback (`VA-API`, `NVENC`, `V4L2`, `VideoToolbox`, `D3D11`), DeepFilterNet3 AI Studio / RNNoise / WebRTC AEC3/AGC + soft-limiter DSP, PipeWire/CoreAudio/WASAPI2 audio, Wayland/X11/macOS/Windows screen sharing, WebRTC media pipelines, 48 kHz polyphonic notification synthesis, and the protocol-blind **`NativeMediaSession` / `NativeMediaController`** contract — **zero** `ironrdp` or protocol-crate dependencies. |
| **`crates/conflux-sfb-media`** | Skype for Business media standards crate owning SDES-SRTP G.722 audio & `[MS-H264PF]` H.264-UC / VbSS video transports, multi-SSRC gallery demuxing, `[MS-RTP]` VSR encrypted RTCP bridge, and `[MS-RDPBCGR]` IronRDP sharer/viewer (`ironrdp` / `ironrdp-server`). The **only** crate in the workspace permitted to depend on `ironrdp*` or GStreamer `srtp*` elements. |
| **`crates/conflux-bbb`** | Pure-Rust BigBlueButton 3.0 (`bbb-webrtc-sfu`) & 4.0 (LiveKit via `conflux-livekit`) GraphQL/WS client, optional mock server, waiting-room lobby, `tldraw` v2 whiteboard, breakouts, live polls, moderation, and inverted **`BbbProvider` / `BbbBackend`** adapter implementing `conflux-core` traits. |
| **`crates/conflux-livekit`** | Pure-Rust LiveKit Signal/Protobuf WS client, optional mock server, shared `LiveKitSession` (`SubscribedQualityUpdate`, Adaptive Stream `UpdateTrackSettings`, DataChannel chat/DM/reactions), and inverted **`LiveKitProvider` / `LiveKitBackend`** adapter. |
| **`crates/conflux-jitsi`** | Pure-Rust Jitsi Meet XMPP-over-WS (RFC 7395), XEP-0045 MUC (`<destroy/>`, `@breakout.<domain>` routing), XEP-0166/0339 Jingle (`source-name`, cam+screenshare `source-add`/`source-remove`, Plan-B `SIM`/`FID` ↔ Unified Plan), Colibri WS/SCTP constraints, Prosody lobby/breakouts, MUC polls, and inverted **`JitsiProvider` / `JitsiBackend`** adapter. |
| **`crates/conflux-matrix`** | Pure-Rust Matrix CS-API `/sync`, MSC3401 `call.member` signaling, `/.well-known/matrix/client` `msc4143` RTC focus discovery, OpenID `lk-jwt-service` LiveKit token exchange (via `conflux-livekit`), `m.typing`, `m.reaction`, `msc4143.raise_hand`, MSC3381 polls, room moderation, and inverted **`MatrixProvider` / `MatrixBackend`** adapter. |
| **`crates/conflux-cms`** | Pure-Rust Cisco Meeting Server Web Bridge 3 WS/HTTP signaling, optional mock server (`/api/configuration`, `/api/join`, `/websockify/` JSON-RPC), Acano SDP normalization, Main + Extended transceivers, host moderation, expired-JWT blackout recovery, and inverted **`CmsProvider` / `CmsBackend`** adapter. |
| **`crates/conflux-sfb`** | Pure-Rust Skype for Business Server 2019/SE anonymous guest client (Join Launcher, MsRtcOAuth, UCWA 2.0, `libnice` OC2007R2 + MRAS `[MS-TURN]`, media negotiation) and inverted **`SfbProvider` / `SfbBackend`** adapter. Optional `media` feature enables `SfbNativeMediaSession` (exposed via opaque `NativeMediaController`), `SfbMediaSession`, and `media_bridge` backed by `conflux-sfb-media` so default builds stay GStreamer-free. |
| **`crates/conflux-sfb-mock`** | Local Skype for Business Server 2019 mock server for deterministic offline and UI E2E testing. |
| **`crates/conflux-ui`** | Native GTK4 desktop client & UI composition root (`registry.rs` is the only production module referencing protocol crates behind `protocol-*` features; zero production dependency on `conflux-sfb-media`). Protocol-blind modules: `app/*`, `prejoin_view/*`, `meeting_view/*`, `settings_dialog` / `settings_dialog_pages` (7 pages: General, Audio, Video & Sharing, Background, Shortcuts, Notifications, Meeting Links), `presenter_window` / `presenter_strip`, `stage/*` (6 layouts: Gallery, Speaker/StripBottom, TopStrip, StripLeft, SideBySide/StripRight, Focus; multi-pin, enlarged self-view, viewport simulcast reporting), `state/*` (atomic `ActiveMeetingState`), `session_machine`, `video_paintable`, `chat`, `presentation`, `config`, `shortcuts`, `theme`, `i18n` (8 locales), `icons` (portable bundled SVG fallbacks), `ui_helpers`, and `#[cfg(any(debug_assertions, feature = "test-harness"))]` `snapshots` / `test_harness`. |
| **`crates/conflux-cli`** | Headless CLI composition root (`lib.rs` registers compiled-in providers behind `protocol-*` features; `probe`, `#[cfg(feature = "protocol-sfb")]` `join`/`turn-probe`/`appshare-probe`, `generate-clips`, and protocol-blind `bots`) plus multi-protocol integration & fuzz-smoke suites (`crates/conflux-cli/tests/*`). |
| **`fuzz/`** | Standalone `cargo-fuzz` / libFuzzer targets (`sframe_e2ee`, `sfb_wire`, `jitsi_jingle`, `cms_bbb_json`) run weekly in `.github/workflows/fuzz.yml`, mirrored by deterministic stable mutation-fuzzing tests in `crates/conflux-cli/tests/parser_fuzz_smoke.rs`. |
| **`packaging/`** | Freedesktop `.desktop` entry, SVG icon, `install-desktop.sh`, and `cargo-deb` packaging metadata. |

---

## 2. Core Architectural Principles

Real-time multi-protocol desktop conferencing apps live at the intersection of **hard real-time media**, **unreliable networks**, **heterogeneous signaling protocols**, and **single-threaded GUI event loops**. Conflux is structured around these principles:

1. **Inverted Dependency DAG & Capability-Driven UI:** All 6 protocol crates (`conflux-{sfb,bbb,livekit,cms,jitsi,matrix}`) implement `conflux-core::{MeetingProvider, MeetingBackend}` directly while remaining free of GTK4, `wgpu`, and default GStreamer dependencies. `conflux-core` has zero protocol dependencies, `conflux-ui` never imports protocol crates outside `registry.rs` (and `test_harness/`) or branches on `protocol_id()`, and native-media backends (SfB SRTP/VbSS/RDP) communicate exclusively through `NativeMediaSession` / `NativeMediaController`. Enforced on every check in <0.2 s by `scripts/check_boundaries.py` (`make boundary-check`).
2. **Protocol-Independent RTC, Effects & Media Layers:** Pure WebRTC (`str0m`), RFC 5766/8656 TURN, SFrame E2EE, simulcast ladders, and adaptive bitrate live in `conflux-rtc`; AI background segmentation & Vulkan/CPU compositing live in `conflux-effects`; GStreamer audio DSP (DeepFilterNet3, RNNoise, AEC3, AGC + soft-limiter), GPU probing/fallback, and screen sharing live in `conflux-media`; SfB-only SDES-SRTP/VSR/`ironrdp` media stays isolated in `conflux-sfb-media`. Every WebRTC protocol automatically inherits every media and effects improvement.
3. **Never Block the UI Main Thread:** Device enumeration (`DevicesInitialized`), VA-API/NVENC GPU probing (`GpuCapabilitiesReady`), lazy `wgpu` shader compilation, network I/O, DNS/STUN/TURN probing, SDP negotiation, and media pipelines all run off the GTK main loop on Tokio / GStreamer threads, communicating via bounded `async_channel` messages and `CoalescedPaintable` latest-frame coalescing.
4. **Generation-Gated Async Lifecycle & Lobby Privacy:** Monotonic `session_gen`, `webrtc_start_gen`, and `breakout_gen` counters gate async UI updates across Join, Leave, Lobby, and Breakout transitions; `ActiveMeetingState` resets atomically on teardown; live mic/camera/SRTP/ScreenCast never start while `stack != "meeting"`; `leave()` is idempotent and Drop guards abort background tasks and stop pipelines.
5. **Graceful Degradation & Transparent Recovery:** Hardware GPU encoders fall back transparently to CPU (`--no-hw-accel` or runtime toggle); network drops trigger bounded exponential backoff with in-place WebRTC rebuild (`ResilientOutboundPump`); congestion scales bitrate, simulcast layers, and resolution smoothly and recovers automatically.
6. **Zero-Trust Security, Privacy & File-Size Hygiene:** Secrets/passcodes/JWTs are redacted from logs and persisted history (`redact_url_secrets`, `e.without_url()`); `reqwest` HTTP clients enforce same-origin redirect policies and SSRF endpoint guards; SRTP/SRTCP loopback `udpsrc` bridges bind strictly to `127.0.0.1`; optional SFrame E2EE authenticates every frame with monotonic replay protection and separated TX/RX key rings; direct date/time handling uses `jiff` (zero direct `chrono` dependencies); `make size-check` enforces a 950-LOC cap for Rust source files; `make privacy-scan` verifies zero local call recording and zero forbidden secrets/domains; release `conflux` binaries compile out `test-harness` code and enable thin LTO + symbol stripping.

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

> Note: `Cargo.toml` sets `default-members` to the pure-Rust crates (`conflux-common`, `conflux-rtc`, `conflux-core`, and the 6 protocol crates), so `cargo test` compiles and runs without GTK4 or GStreamer C `-dev` headers (`libnice-dev` is still required by `conflux-sfb` via `pkg-config`).

---

## 4. Development, CLI & Testing Commands

All canonical developer & CI targets are exposed via `make <target>` (and equivalent `just <target>` recipes in `justfile`):

### Static Analysis, Boundaries, Fuzzing & Automated Workspace Tests
```bash
# Fast inner-loop static checks (~15 s): size-check, boundary-check, privacy-scan, fmt, workspace Clippy
make check-fast

# Individual static guards & local pre-commit hook (<2 s)
make size-check      # 950-LOC cap for new Rust files (scripts/check_file_sizes.py)
make boundary-check  # zero UI/CLI protocol leaks, pure crates, portable icons (scripts/check_boundaries.py)
make privacy-scan    # forbidden domain/secret & no-local-recorder policy scan
make install-hooks   # symlink .git/hooks/pre-commit -> scripts/git-pre-commit

# Full static verification: check-fast + all 7 standalone crate checks + 12 single-protocol feature checks
make check

# Fast pure-Rust & adapter tests
make test-fast       # conflux-ui --lib + default-members --lib
make test-parity     # wire-parity & anti-leak unit tests across audited protocols
make test-core       # conflux-core + all 6 protocol adapters (--lib) + conflux-cli --test resilience_faults
make fuzz-smoke      # 12,000+ deterministic mutations across SFrame, SfB, Jitsi, CMS, BBB, LiveKit & Matrix parsers

# Headless GTK4 UI verification (runs under Xvfb / headless display)
make test-ui-fast    # conflux-ui --lib + atspi_smoke (~10 s)
make test-ux FILTER=R22.3  # targeted or full headless GTK4 UX regression suite
make test-ui         # test-ui-fast + ui_e2e + all 21 ui_snapshots
make test-matrix     # Tier 1 headless Docker DE/display/audio/no-GPU matrix (sway|kwin|x11-hicolor|minimal-nogpu-vp8)

# Full CI-equivalent check + workspace test suite
make test-all
```

### Headless CLI Usage
```bash
# Probe any supported meeting URL without launching GTK4
cargo run -p conflux-cli -- probe "https://meet.example.com/alice.organizer/MEETINGID"

# Run the local SfB mock server + connect via CLI or GTK4
cargo run -p conflux-sfb-mock
cargo run -p conflux-cli -- join "http://127.0.0.1:8443/alice.organizer/MOCK1234" --name "Felix Wagner"

# Build & atomically install optimized binaries to ~/.local/bin
make install         # conflux + conflux-cli (release-fast)
make install-ui      # conflux only (release-fast)
make install-release # ThinLTO full release binaries
```

### Local Docker Live Integration Suites & Profiling
See [docs/TEST_MATRIX.md](docs/TEST_MATRIX.md) for the complete matrix and live vs. offline verification status:
```bash
make verify-live PROTO=bbb3
make verify-live PROTO=bbb4
make verify-live PROTO=livekit
make verify-live PROTO=jitsi
make verify-live PROTO=matrix
make profile-live PROFILE_SECS=10
```

### Regenerating UI Screenshots
All 21 screenshots in `docs/screenshots/` (`01_join_screen.png` – `21_settings_video_codec.png`) are generated deterministically by the headless GTK4 snapshot test:
```bash
CONFLUX_UI_SNAPSHOT_DIR="$PWD/docs/screenshots" cargo test -p conflux-ui --test ui_snapshots
```
