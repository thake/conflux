# Conflux — AI & Developer Engineering Guide

Conflux is a native Linux GTK4 + Rust multi-protocol video conferencing client supporting:
- **Skype for Business Server 2019** (`conflux-sfb`)
- **BigBlueButton 3.0 (SFU) & 4.0 (LiveKit)** (`conflux-bbb`)
- **Cisco Meeting Server Web Bridge 3** (`conflux-cms`)
- **Jitsi Meet** (`conflux-jitsi`)
- **Standalone LiveKit Meet** (`conflux-livekit`)
- **MatrixRTC / Element Call** (`conflux-matrix`)

## Hard Rules (Never Violate)
1. **No local meeting recorders** anywhere in code, UI, CLI, or docs (privacy & legal constraint).
2. **No third-party/government domains, room IDs, IPs, or secrets** in code, tests, logs, commits, or docs. Always redact tokens/passcodes/secrets in logs and persisted settings (`redact_url_secrets`). Real live server URLs **may and should** be used ephemerally in memory (via anonymizing wire-tap proxies) to reverse-engineer and verify closed protocols against official clients — never compare mock client vs. mock server as a substitute for real-server verification.
3. **Headless UI testing only** — never launch visible desktop windows from automated tests. All GTK4 tests run under Xvfb/headless harness (`tests/ui_e2e.rs`, `tests/ui_snapshots.rs`, `tests/atspi_smoke.rs`).
4. **Hardware acceleration must remain disableable** (`--no-hw-accel` / Settings toggle).
5. **Preserve protocol crate & feature-flag isolation:** `conflux-core` and all 6 protocol crates (`conflux-{sfb,bbb,livekit,cms,jitsi,matrix}`) MUST compile independently with zero unrelated protocols, and both `conflux-cli` and `conflux-ui` MUST compile cleanly with `--no-default-features --features protocol-{sfb,bbb,livekit,cms,jitsi,matrix}` (checked in `make check` and CI).
6. **Keep files AI-sized (~400–800 lines target, 950 LOC hard cap for new files):** Enforced by `make size-check` (`scripts/check_file_sizes.py`). Split new features or large test suites into focused sibling modules instead of growing monoliths.
7. **Deterministic tests:** Prefer event-driven triggers (e.g., firing after SDP answer or via `tokio::sync::Notify`) over tight wall-clock `sleep(ms)` timers that can flake under debug-mode DTLS cert generation.
8. **Honest verification & scope-gap reporting:** Every test summary, protocol audit, and matrix update MUST explicitly distinguish what was proven on a **real live server** vs. **mock/unit tests only** vs. **not tested** (e.g., lobby-only captures, empty rooms, simulated faults, or unverified media/moderation paths). Never omit untested areas.

## Workspace Layout

| Crate | Purpose |
|---|---|
| `crates/conflux-common` | Shared browser UA, `Accept-Language`, `derive_http_origin`, proxy helpers, and URL query redaction |
| `crates/conflux-rtc` | Pure-Rust `str0m` WebRTC, RFC 5766/8656 TURN, SFrame E2EE, simulcast plans, adaptive quality, codec/hwaccel state (zero GStreamer/`wgpu`/`ironrdp`) |
| `crates/conflux-core` | Pure protocol-agnostic traits (`MeetingProvider`, `MeetingBackend`, `Capabilities`, `ConferenceEvent`, `MeetingCommand`, `ConferenceMediaBridge`, `ProtocolRegistry`) + `resilience` (zero protocol crate deps, zero GStreamer/`wgpu`/`ironrdp`) |
| `crates/conflux-effects` | Local AI background segmentation (`tract-onnx`/`tract-wgpu`), Vulkan compute shaders (`wgpu`), presets, and looping video backgrounds |
| `crates/conflux-media` | Core GStreamer capture/encode/decode, VA-API/NVENC/V4L2 probing, DeepFilterNet3/RNNoise DSP, Wayland/X11 screenshare, WebRTC media pipelines, and the protocol-blind `NativeMediaSession` contract (zero `ironrdp`) |
| `crates/conflux-sfb-media` | Skype for Business SDES-SRTP G.722/H.264-UC transports, `[MS-RTP]` VSR RTCP bridge, and `[MS-RDPBCGR]` IronRDP sharer/viewer (only crate with `ironrdp` / GStreamer `srtp*`) |
| `crates/conflux-sfb` | SfB 2019 UCWA 2.0 / `[MS-TURN]` / ICE / X-DATA client + `SfbProvider` / `SfbBackend` adapter (optional `media` feature for `SfbNativeMediaSession`, `SfbMediaSession`, & `media_bridge`) |
| `crates/conflux-sfb-mock` | Deterministic mock SfB server for offline E2E tests |
| `crates/conflux-bbb` | BigBlueButton 3.0/4.0 GraphQL WS, SFU, whiteboard, polls, breakouts, mock server + `BbbProvider` / `BbbBackend` adapter |
| `crates/conflux-cms` | Cisco Meeting Server Web Bridge 3 WS/HTTP signaling, moderation, mock server + `CmsProvider` / `CmsBackend` adapter |
| `crates/conflux-jitsi` | Jitsi XMPP-over-WS, MUC, Jingle-to-Unified-Plan SDP, Colibri, polls, breakouts + `JitsiProvider` / `JitsiBackend` adapter |
| `crates/conflux-livekit` | LiveKit protobuf WS signaling, auto-reconnect, mock server + shared `LiveKitSession` & `LiveKitProvider` / `LiveKitBackend` adapter |
| `crates/conflux-matrix` | Matrix CS-API `/sync`, MSC3401, OpenID → `lk-jwt-service`, polls, reactions + `MatrixProvider` / `MatrixBackend` adapter |
| `crates/conflux-ui` | GTK4 desktop client & composition root (`registry.rs` registers protocol providers; rest of UI is protocol-blind), i18n (8 locales), headless UI tests |
| `crates/conflux-cli` | Headless CLI composition root, diagnostics/probing, bot swarm, and multi-protocol integration test suites |

## Critical UI & Session Invariants
- **Generation-gated session isolation:**
  - `session_gen` (`AtomicU64`): incremented on every Join, Leave (`wire_leave`), and server-initiated exit (`cleanup_session_on_exit`). All backend-produced UI events are wrapped in `UiMsg::SessionScoped { session_gen, msg }` and dropped immediately if stale.
  - `webrtc_start_gen` (`AtomicU64`): tags `UiMsg::WebRtcMediaReady` / `WebRtcMediaFailed` and cancels stale in-flight `start_webrtc_media()` tasks across Lobby/Breakout transitions.
  - `breakout_gen` (`AtomicU64`): guards `SwitchToBreakoutRoom` and `ReturnToMainRoom` so abandoned breakout joins never overwrite `active_backend` or drop `parked_main_backend`.
- **Lobby privacy invariant:** Never start live mic/camera/SRTP/ScreenCast while `stack != "meeting"`. Entering Lobby from an active call must tear down live media, release screen-sleep inhibition, clear coupled widgets, and re-arm `webrtc_media_pending`.
- **Capability-driven UI:** Dock controls (`share_btn`, `polls_dock_btn`, `breakouts_dock_btn`, `raise_hand_btn`, `reactions_btn`, whiteboard toolbar) are strictly driven by `Capabilities`. Revoking `caps.screenshare` mid-share must immediately stop active local capture & Presenter Companion.
- **Locale parity:** Every `tr*()` key must exist with matching placeholders across all 8 JSON files in `crates/conflux-ui/locales/` (enforced by `i18n::tests::all_locales_parse_and_have_100_percent_key_and_placeholder_parity`).
- **Subscription ordering:** Always subscribe to protocol client event channels *before* awaiting SDP/media publish (`publish_audio_and_video`, `establish_cms_webrtc_peer`) so startup reconnect/advertisement events are never lost.
- **Portability & UX guardrails (never regress):**
  - **Portable icons only:** Route all GTK4 symbolic icon buttons/images through `crates/conflux-ui/src/icons.rs` (`set_button_portable_icon`, `set_menu_button_portable_icon`, `make_portable_icon_image*`) with bundled SVG fallbacks — never leave raw `.icon_name(...)` on core controls that break on non-Adwaita themes.
  - **URL-safe HTTP errors:** Every protocol crate's `From<reqwest::Error>` and manual HTTP error formatting MUST strip URLs via `e.without_url()` (and UI error banners/logs apply `conflux_common::redact_url_secrets` as defense-in-depth).
  - **Never block the GTK4 main thread on GPU/device probes:** Keep device enumeration (`UiMsg::DevicesInitialized`), VA-API/NVENC probing (`try_cached_active_summary_label` + `UiMsg::GpuCapabilitiesReady`), and Vulkan/wgpu shader compilation off the GTK4 main thread, and initialize `wgpu` effects lazily (only when a background effect is active) to avoid startup overhead and exit-time driver races.
  - **Narrow-viewport & HiDPI fit:** All sidebar drawers (`220px` min width at `<800px` windows) and Settings pages (`740px` default) MUST use ellipsizing labels/dropdowns or vertical stacking so localized labels (DE/ES/PL/NL) never clip off-screen with `hscrollbar_policy(Never)`.
  - **Desktop & multi-monitor respect:** Honor explicit user `ShareStartMode::FullWindow` (never force Minimal Mode on KDE/X11/tiling WMs), keep `CoalescedPaintable`'s FrameClock stall watchdog active for occluded windows, and wire standard `Ctrl+Q` (`app.quit`) cleanly through `window.close()`.

## Protocol Boundary Ground Rules (Where Protocol-Specific Code Is Allowed)

The workspace dependency DAG is inverted so **composition roots depend downward on protocol crates, protocol crates depend downward on pure `conflux-core` + `conflux-rtc`, and shared core/media crates carry zero protocol-crate dependencies**:

| Layer / Crate | Protocol-Specific Code Allowed? | Hard Boundary (Compiler-Enforced Where Possible) |
|---|---|---|
| **Protocol crates** (`conflux-{sfb,bbb,cms,jitsi,livekit,matrix}`) | **Yes (100% owner)** | Owns wire signaling, auth, URL parsing, reconnect quirks, mock servers, **and** its `MeetingProvider` / `MeetingBackend` adapter. Default builds depend only on `conflux-common`, `conflux-rtc`, and `conflux-core` (plus `conflux-livekit` for BBB 4.0 & MatrixRTC; `conflux-sfb-media` is opt-in behind `conflux-sfb/media`). **Zero** GTK4, **zero** GStreamer/`wgpu`/`ironrdp` in default builds, **zero** cross-protocol imports. |
| **SfB media crate** (`conflux-sfb-media`) | **SfB media standards only** | Owns SDES-SRTP G.722/H.264-UC, `[MS-RTP]` VSR, `[MS-H264PF]` PACSI, and `[MS-RDPBCGR]` IronRDP sharer/viewer. The **only** crate in the workspace permitted to depend on `ironrdp` / `ironrdp-server` or GStreamer `srtp*` elements. Never imported by `conflux-core`, `conflux-rtc`, `conflux-media`, `conflux-effects`, or non-SfB protocol crates. |
| **Core contracts crate** (`conflux-core`) | **No (zero protocol deps)** | Pure abstract traits (`MeetingProvider`, `MeetingBackend`, `Capabilities`, `ConferenceEvent`, `MeetingCommand`, `ConferenceMediaBridge`, `ProtocolRegistry`, `SlideImageBytes`) and generic `resilience` helpers. Depends **only** on `conflux-common` + `conflux-rtc`. **Never** add any `conflux-{sfb,bbb,cms,jitsi,livekit,matrix}` dependency (not even in `[dev-dependencies]`). |
| **Pure RTC crate** (`conflux-rtc`) | **Standards only (no protocol names)** | Generic WebRTC (`str0m`), RFC 5766/8656 TURN, SFrame E2EE, simulcast ladders, codec policy, adaptive bitrate, and global `--no-hw-accel` state configured via typed options/enums. **Zero** GStreamer, **zero** `wgpu`, **zero** `ironrdp`, **zero** protocol branches. |
| **Media & Effects crates** (`conflux-media`, `conflux-effects`) | **No (protocol-blind)** | Generic GStreamer audio/video capture/encode/decode, GPU probing, DeepFilterNet3/RNNoise DSP, Wayland/X11 screenshare (`conflux-media`), and local AI segmentation/`wgpu` shaders (`conflux-effects`). **Zero** `ironrdp`, **zero** protocol crate dependencies, **zero** product/URL branching. |
| **Composition roots** (`conflux-ui`, `conflux-cli`) | **Registry wiring only** | Top of the DAG: depends on the 6 protocol crates (behind optional `protocol-*` Cargo features) **strictly inside `crates/conflux-ui/src/registry.rs` and `crates/conflux-cli/src/lib.rs`** to register compiled-in `MeetingProvider`s into `ProtocolRegistry` (plus `conflux-cli`'s `#[cfg(feature = "protocol-sfb")]` diagnostic subcommands `turn-probe`/`appshare-probe`/`join` and integration tests). Every other module in `conflux-ui` and `conflux-cli` (`probe`, `bots`, `generate-clips`) stays **100% protocol-blind**. |

**Specific rules enforced on all new code:**
1. **Zero protocol crate imports in `conflux-ui` outside `registry.rs` (and `test_harness/`):** Never import `conflux_{sfb,bbb,cms,jitsi,livekit,matrix}` or `conflux_sfb_media` in any production UI module outside `crates/conflux-ui/src/registry.rs`. `conflux-ui` MUST keep zero production dependency on `conflux-sfb-media` and keep all 6 protocol crates optional behind `protocol-*` features. All UI behavior must be driven strictly by `conflux_core::{Capabilities, ReactionPalette, ScreenAudioMode, ConferenceEvent, MeetingCommand, WebRtcMediaCommand, ConferenceMediaBridge}` and `conflux_media::{NativeMediaSession, NativeMediaEvent, NativeMediaTelemetry}`.
2. **No `protocol_id()` behavioral branches in `conflux-ui`:** If a protocol differs in behavior (e.g. screenshare FPS, breakout duration, audio mixing, reaction set, moderation action), model it as a typed field/enum on `Capabilities`, `ConferenceMediaBridge`, or `NativeMediaSession` — never `if protocol_id == "bbb"`. *(Only cosmetic display formatting and same-protocol origin checks like `validate_breakout_join_url` may inspect `protocol_id`.)*
3. **Native-media protocols stay behind `NativeMediaSession`:** Any backend whose media runs directly on GStreamer transports instead of `ConferenceMediaBridge` (such as Skype for Business SRTP/VbSS/RDP via `SfbNativeMediaSession`) MUST live completely inside its own protocol crate (behind an optional `media` feature) and expose only an opaque `NativeMediaController` via `MeetingBackend::native_media_controller()`.
4. **Ephemeral state belongs in `ActiveMeetingState`:** Any per-meeting UI state must live inside `crates/conflux-ui/src/state/active_meeting.rs` so `reset_active_meeting()` clears it atomically across Lobby, Breakout, and Leave transitions regardless of protocol.
5. **In-meeting actions go through `MeetingCommand`:** Prefer `backend.send_command(MeetingCommand::...)` over adding new optional controller `Arc<Mutex<Option<Arc<dyn ...>>>>` slots on `AppContext`.
6. **Keep protocol crates GStreamer-free:** Never add `conflux-media`, `conflux-effects`, `gstreamer`, `wgpu`, or `gtk4` to default dependencies (or `dev-dependencies`) of `conflux-core`, `conflux-rtc`, or `conflux-{sfb,bbb,cms,jitsi,livekit,matrix}` so `cargo test` on workspace `default-members` always compiles and runs cleanly without system GStreamer/GTK headers. Put multi-protocol GStreamer/live integration tests in `crates/conflux-cli/tests/`.

## Workflow & Alignment Rules
- **TDD for every bug fix:** Whenever a bug is found (by the user, a live test, or a code/UX audit), fix it using strict Test-Driven Development:
  1. Write a failing regression test that reproduces the bug first (or tests the pure-logic boundary if the failure depends on external hardware/DE/WAN state, and explicitly note the external gap).
  2. Run that test and confirm it fails for the expected reason before changing production code.
  3. Implement the fix and confirm the new test + full verification gate pass.
- **Default grilling before non-trivial new features:** Before implementing a new user-facing feature (new UX flow, layout mode, shortcut, notification/default behavior change, or multi-monitor behavior), ask 2–4 concise, targeted clarifying questions up front (defaults, edge cases, protocol/DE differences) via `ask_question` before writing code — unless the user explicitly asks to decide autonomously or runs a self-contained `/goal` loop.
- **Fast iteration, full gate before commit:** During active iteration, use `make check-fast` + targeted single-crate tests or `make test-ux FILTER=...` for ~15–30 s feedback; before committing any round or milestone, always run the full verification suite (`make check`, `make test-core`, and `make test-ui`).

## Canonical Commands

Use `make <target>` (or `just <target>` if `just` is installed). Default `CARGO_BUILD_JOBS=2` keeps RAM/CPU safe alongside Docker stacks.

| Command | Purpose |
|---|---|
| `make check-fast` | Fast inner-loop static checks (~15 s): `size-check`, `boundary-check`, `privacy-scan`, `fmt --check`, `clippy --workspace --all-targets -- -D warnings` |
| `make check` | `check-fast` + all 7 standalone crate checks + all 12 warning-free `conflux-cli` & `conflux-ui` single-protocol feature-flag isolation checks (`RUSTFLAGS="-D warnings"`) |
| `make size-check` | Enforce 950-LOC cap for new Rust files + one-way legacy size ratchet (`scripts/check_file_sizes.py`) |
| `make boundary-check` | Sub-second static architectural boundary guard (`scripts/check_boundaries.py`: zero UI/CLI protocol leaks, pure crates, portable icons) |
| `make test-fast` | Fast pure-Rust unit tests (`conflux-ui --lib` + pure `default-members`: `common`, `rtc`, `core`, and all 6 protocol crates + adapters) |
| `make test-parity` | Wire-parity & anti-leak unit tests across `conflux-{common,rtc,bbb,jitsi,livekit,matrix,cms,sfb}` |
| `make test-core` | `conflux-core` + all 6 protocol crate adapters (`--lib`) + `conflux-cli --test resilience_faults` (`--test-threads=2`) |
| `make test-ux FILTER=R22.3` | Run a single filtered UX regression case (or all if `FILTER` omitted) |
| `make test-ui-fast` | Fast headless GTK4 check (~10 s): `conflux-ui --lib` + `atspi_smoke` |
| `make test-ui` | Full headless GTK4 `test-ui-fast` + `ui_e2e` + `ui_snapshots` (`--test-threads=1`) |
| `make test-matrix` | Run Tier 1 headless Docker DE/display/audio/no-GPU matrix (`sway\|kwin\|x11-hicolor\|minimal-nogpu-vp8`) |
| `make verify-live PROTO=bbb4` | Start local Docker stack (`bbb3\|bbb4\|jitsi\|matrix\|livekit`), run live E2E, auto-teardown |
| `make profile-live PROFILE_SECS=10` | Sample per-thread delta CPU%, RSS, FDs, GPU env, and redacted logs from a live `conflux` process |
| `make test-all` | Full CI-equivalent check + workspace test suite |
| `make install` | Release build + atomic install to `~/.local/bin/conflux` |
| `make install-hooks` | Install opt-in `<2 s` local Git `pre-commit` hook (`privacy`, `size`, `boundaries`, `fmt`) |
| `make privacy-scan` | Scan working tree diff for forbidden CMS domains/secrets or local recorders |
