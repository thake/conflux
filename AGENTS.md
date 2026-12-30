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
5. **Preserve protocol feature isolation** in `conflux-core`: `--no-default-features --features protocol-{sfb,bbb,livekit,cms,jitsi,matrix}` must always compile cleanly (checked in CI).
6. **Keep files AI-sized (~400–800 lines target, 950 LOC hard cap for new files):** Enforced by `make size-check` (`scripts/check_file_sizes.py`). Split new features or large test suites into focused sibling modules instead of growing monoliths.
7. **Deterministic tests:** Prefer event-driven triggers (e.g., firing after SDP answer or via `tokio::sync::Notify`) over tight wall-clock `sleep(ms)` timers that can flake under debug-mode DTLS cert generation.
8. **Honest verification & scope-gap reporting:** Every test summary, protocol audit, and matrix update MUST explicitly distinguish what was proven on a **real live server** vs. **mock/unit tests only** vs. **not tested** (e.g., lobby-only captures, empty rooms, simulated faults, or unverified media/moderation paths). Never omit untested areas.

## Workspace Layout

| Crate | Purpose |
|---|---|
| `crates/conflux-common` | Shared browser UA, `Accept-Language`, `derive_http_origin`, and URL query redaction |
| `crates/conflux-sfb` | UCWA 2.0 / SfB 2019 signaling, auth, chat, roster, RDP application sharing |
| `crates/conflux-sfb-mock` | Deterministic mock SfB server for offline E2E tests |
| `crates/conflux-bbb` | BigBlueButton 3.0/4.0 GraphQL WS, SFU, whiteboard, polls, breakouts, mock server |
| `crates/conflux-cms` | Cisco Meeting Server Web Bridge 3 WS/HTTP signaling, moderation, mock server |
| `crates/conflux-jitsi` | Jitsi XMPP-over-WS, MUC, Jingle-to-Unified-Plan SDP, Colibri, polls, breakouts |
| `crates/conflux-livekit` | LiveKit protobuf WS signaling, auto-reconnect, full-rejoin roster sync, mock server |
| `crates/conflux-matrix` | Matrix CS-API `/sync`, MSC3401, OpenID → `lk-jwt-service`, polls, reactions |
| `crates/conflux-media` | GStreamer audio/video, `str0m` WebRTC, SRTP, TURN/ICE, simulcast, E2EE, AI blur/DeepFilterNet |
| `crates/conflux-core` | Unified `MeetingBackend` / `MeetingProvider` trait adapters + resilience helpers |
| `crates/conflux-ui` | GTK4 desktop client (`lib.rs` + thin `main.rs`), i18n (8 locales), headless UI tests |
| `crates/conflux-cli` | Headless CLI diagnostics & protocol probing tool |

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

| Layer / Crate | Protocol-Specific Code Allowed? | Hard Boundary |
|---|---|---|
| **Protocol crates** (`conflux-{sfb,bbb,cms,jitsi,livekit,matrix}`) | **Yes (100% owner)** | Wire signaling, auth, URL parsing, reconnect quirks, mock servers. No GTK, no GStreamer, no cross-protocol imports (only `conflux-livekit` may be shared by BBB 4.0 and MatrixRTC). |
| **Media crate** (`conflux-media`) | **Standards only (no protocol names)** | Generic media/network standards (WebRTC/`str0m`, SDES-SRTP, `[MS-RTP]` VSR, RDP, SFrame, TURN/STUN, GStreamer, GPU/DSP) configured via typed options/enums. Never branch on conferencing products or signaling URLs. |
| **Core crate** (`conflux-core`) | **Adapters only (`protocol-*` feature-gated)** | Translates each protocol into unified `MeetingProvider`, `MeetingBackend`, `Capabilities`, `ConferenceEvent`, `MeetingCommand`, `ConferenceMediaBridge`, and `SfbMediaSession`. Every adapter must stay isolated behind its `#[cfg(feature = "protocol-<name>")]` flag. |
| **UI & CLI crates** (`conflux-ui`, `conflux-cli`) | **No (protocol-blind by default)** | Drive all UI behavior from `Capabilities`, `ReactionPalette`, `ScreenAudioMode`, `ConferenceEvent`, `MeetingCommand`, and `WebRtcMediaCommand`. Never add `[dependencies]` on `conflux-{bbb,cms,jitsi,livekit,matrix}` (`dev-dependencies` for mock E2E tests only). |

**Specific rules enforced on all new code:**
1. **No `protocol_id()` behavioral branches in `conflux-ui`:** If a protocol differs in behavior (e.g. screenshare FPS, breakout duration, audio mixing, reaction set, moderation action), model it as a typed field/enum on `Capabilities` or `ConferenceMediaBridge` in `conflux-core` — never `if protocol_id == "bbb"`. *(Only cosmetic display formatting and same-protocol origin checks like `validate_breakout_join_url` may inspect `protocol_id`.)*
2. **One-way ratchet on legacy SfB UI plumbing:** `conflux-ui` still carries a legacy `conflux-sfb` dependency for native G.722/H.264-UC SRTP, VbSS, and RDP pipelines. **Never** add new `conflux_sfb::*` imports, new SfB fields on `AppContext`/`MediaState`, or new `if webrtc { ... } else if srtp { ... }` branches outside `state/media_controls.rs`, `app/vbss.rs`, and `conference_events/sfb_media.rs`; route new SfB session state through `conflux_core::SfbMediaSession`.
3. **Ephemeral state belongs in `ActiveMeetingState`:** Any per-meeting UI state must live inside `crates/conflux-ui/src/state/active_meeting.rs` so `reset_active_meeting()` clears it atomically across Lobby, Breakout, and Leave transitions regardless of protocol.
4. **In-meeting actions go through `MeetingCommand`:** Prefer `backend.send_command(MeetingCommand::...)` over adding new optional controller `Arc<Mutex<Option<Arc<dyn ...>>>>` slots on `AppContext`.

## Workflow & Alignment Rules
- **TDD for every bug fix:** Whenever a bug is found (by the user, a live test, or a code/UX audit), fix it using strict Test-Driven Development:
  1. Write a failing regression test that reproduces the bug first (or tests the pure-logic boundary if the failure depends on external hardware/DE/WAN state, and explicitly note the external gap).
  2. Run that test and confirm it fails for the expected reason before changing production code.
  3. Implement the fix and confirm the new test + full verification gate pass.
- **Default grilling before non-trivial new features:** Before implementing a new user-facing feature (new UX flow, layout mode, shortcut, notification/default behavior change, or multi-monitor behavior), ask 2–4 concise, targeted clarifying questions up front (defaults, edge cases, protocol/DE differences) via `ask_question` before writing code — unless the user explicitly asks to decide autonomously or runs a self-contained `/goal` loop.
- **Fast iteration, full gate before commit:** During active iteration, use `make check` + targeted single-crate tests or `make test-ux FILTER=...` for ~20–40 s feedback; before committing any round or milestone, always run the full verification suite (`make check`, `make privacy-scan`, `make test-core`, and `make test-ui`).

## Canonical Commands

Use `make <target>` (or `just <target>` if `just` is installed). Default `CARGO_BUILD_JOBS=2` keeps RAM/CPU safe alongside Docker stacks.

| Command | Purpose |
|---|---|
| `make check` | `size-check`, `cargo fmt --check`, `clippy --workspace --all-targets -- -D warnings`, all 6 protocol feature-flag isolation checks |
| `make size-check` | Enforce 950-LOC cap for new Rust files + one-way legacy size ratchet (`scripts/check_file_sizes.py`) |
| `make test-fast` | Fast pure-Rust unit tests (`conflux-ui --lib` + pure protocol crates) |
| `make test-parity` | Wire-parity & anti-leak unit tests across `conflux-{common,bbb,jitsi,livekit,matrix,core}` |
| `make test-core` | `conflux-core --lib` + `resilience_faults` (`--test-threads=2`) |
| `make test-ux FILTER=R22.3` | Run a single filtered UX regression case (or all if `FILTER` omitted) |
| `make test-ui` | Full headless GTK4 `ui_e2e` + `atspi_smoke` + `ui_snapshots` (`--test-threads=1`) |
| `make test-matrix` | Run Tier 1 headless Docker DE/display/audio/no-GPU matrix (`sway\|kwin\|x11-hicolor\|minimal-nogpu-vp8`) |
| `make verify-live PROTO=bbb4` | Start local Docker stack (`bbb3\|bbb4\|jitsi\|matrix\|livekit`), run live E2E, auto-teardown |
| `make profile-live PROFILE_SECS=10` | Sample per-thread delta CPU%, RSS, FDs, GPU env, and redacted logs from a live `conflux` process |
| `make test-all` | Full CI-equivalent check + workspace test suite |
| `make install` | Release build + atomic install to `~/.local/bin/conflux` |
| `make privacy-scan` | Scan working tree diff for forbidden CMS domains/secrets or local recorders |
