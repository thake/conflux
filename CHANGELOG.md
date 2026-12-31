# Changelog — Conflux

All notable changes to Conflux are documented in this file.

## [0.1.0] - 2026-12-31

Initial public release of **Conflux**, a native Linux GTK4 + Rust multi-protocol video conferencing client with zero browser/Electron overhead and zero local recording.

### Supported Platforms (7 Protocols across 6 Protocol Crates)
- **BigBlueButton 3.0 (SFU) & 4.0 (LiveKit)** (`conflux-bbb`): GraphQL WebSocket signaling, `bbb-webrtc-sfu` & LiveKit media, interactive `tldraw` v2 whiteboard & PDF/image slide upload/navigation, breakout room templates & live attendee move, live multi-choice polls, private/public chat, emoji reactions, raise hand, lobby admission, and host moderation.
- **Jitsi Meet** (`conflux-jitsi`): XMPP-over-WebSocket, XEP-0045 MUC, Jingle Plan-B↔Unified-Plan SDP, Colibri `ReceiverVideoConstraints` / `SenderVideoConstraints`, simultaneous 3-layer webcam + desktop screen share, Prosody lobby & `@breakout.<domain>` rooms, MUC polls, reactions, moderator controls, and SFrame E2EE.
- **MatrixRTC / Element Call** (`conflux-matrix`): Matrix CS-API `/sync`, `/.well-known/matrix/client` discovery, MSC3401 `call.member`, OpenID → `lk-jwt-service` LiveKit SFU, Matrix timeline chat, MSC3381 polls, reactions, raise hand, typing indicators, kick moderation, and SFrame E2EE.
- **Cisco Meeting Server Web Bridge 3** (`conflux-cms`): `/invited.sf` & `/<locale>/meeting/<id>` URLs with automatic passcode prompts, `/branding/*` cookie priming, `/websockify/` RPC & auto-reconnect, desktop-Chrome wire parity, `Extended` screen share, chat, raise hand, lobby, and host moderation.
- **Skype for Business Server 2019 / SE** (`conflux-sfb`, `conflux-sfb-media`): Join Launcher / `escapedXML` discovery (`meet.`, `lync15://`, `sfb://`), UCWA 2.0 anonymous join & lobby state machine, `libnice` (`OC2007R2`) ICE & `[MS-TURN]` MRAS relay, SDES-SRTP G.722 & H.264/`X-H264UC` Gallery View with `[MS-RTP]` VSR, VbSS (`RTCASMCU`) & IronRDP `x-data` screen sharing, chat, typing indicators, and organizer moderation.
- **Standalone LiveKit Meet** (`conflux-livekit`): Protobuf WebSocket signaling with automatic reconnect & publisher rebuild, 2/3-layer simulcast with `SubscribedQualityUpdate` layer pausing, viewport-aware Adaptive Stream, public & direct chat (`lk.chat` / `lk.chat.dm`), reactions, dedicated `ScreenShareAudio`, and SFrame E2EE.

### Media, Effects & WebRTC (`conflux-rtc`, `conflux-media`, `conflux-effects`)
- **Pure-Rust WebRTC & Firewall Traversal:** `str0m` DTLS-SRTP/ICE engine, RFC 5766/8656 `TURN-UDP` / `TURN-TCP` / `turns:` `TURN-TLS` relays, and optional **SFrame AES-128-GCM** end-to-end encryption with HKDF key ratcheting, replay protection, and verified bidirectional Chrome WebCrypto H.264/Opus interop.
- **GPU Acceleration & Adaptive Video:** Hardware-aware codec negotiation (`Auto (GPU)` / `H.264` / `VP8` / `VP9 SVC` / `AV1` across VA-API, NVENC, QSV, V4L2, VideoToolbox, and D3D11) with mandatory `--no-hw-accel` / Settings CPU fallback, 360p–1080p presets, host-adaptive simulcast ladders, TWCC/REMB/VSR bandwidth adaptation, and WebRTC-style screenshare bitrate frame dropper + CPU overuse frame detector.
- **Studio Audio DSP:** **DeepFilterNet3 AI Studio** (default) & **RNNoise** noise suppression, WebRTC AEC3/AGC (6 dB headroom) with tanh soft-limiter & mic clipping alert, and PipeWire AEC auto-bypass.
- **Local AI Background Effects:** Embedded segmentation (`tract-onnx` / lazy `tract-wgpu` Vulkan compute) with halo-free guided-filter blur, built-in & custom image/looping-video virtual backgrounds, and ordered per-room / breakout auto-assign rules.
- **Screen Sharing:** Wayland XDG Desktop Portal / PipeWire and X11 capture up to `1920×1080` with simultaneous active webcam, screen audio (continues while mic is muted), and external GNOME/PipeWire stop recovery.

### Desktop UI (`conflux-ui`) & CLI (`conflux-cli`)
- **Architecture:** 15-crate inverted workspace with zero protocol-crate leaks in `conflux-core`, `conflux-rtc`, `conflux-media`, `conflux-effects`, `conflux-ui` (outside `registry.rs`), and `conflux-cli`; all 6 protocols are independently feature-gated.
- **Pre-Join & Room Management:** Green Room camera preview & always-on mic meter, Saved Rooms with custom names & `#tags`, Recent Rooms with secret redaction, Quick Search, automatic per-host display-name recall, auto-detected E2EE passphrase & CMS passcode prompts, and built-in Meeting Links Help.
- **Layouts & Presenter Mode:** 6 switchable layouts (`Gallery`, `Strip Bottom / Speaker`, `Strip Top`, `Strip Left`, `Strip Right / Side-by-Side`, `No Strip / Focus`) with gallery paging across all modes, active-speaker highlighting, raised-hand badges, multi-pin spotlight, and dual-monitor **Presenter Companion** (`Minimal` floating strip & `2nd Monitor` gallery mode).
- **Ergonomics, Portability & Accessibility:** Stepped dark theme (plus Light & System + Dark Calls), GNOME-style sidebar Settings, Live Diagnostics HUD (`Ctrl+Shift+I`), configurable keyboard shortcuts, portable sound cues with PCM fallback, bundled portable symbolic SVG icons, AT-SPI2 accessibility, and 8 full locales (`en`, `de`, `fr`, `es`, `it`, `pt`, `nl`, `pl`).

### Packaging, Security & Quality Gates
- **Linux Packaging:** Freedesktop `.desktop` entry with 8 URL scheme handlers (`lync15://`, `sfb://`, `livekit://`, `jitsi://`, `org.jitsi.meet://`, `matrix://`, `element://`, `cms://`), SVG icon, `packaging/install-desktop.sh`, `cargo-deb` `.deb` metadata, and GitHub Actions auditable `x86_64` + `aarch64` `.deb` / `.tar.gz` / `SHA256SUMS.txt` release pipeline.
- **Security & Privacy:** Strictly zero local meeting recording anywhere (enforced by automated privacy scan), URL/secret redaction in logs and persisted config, TLS & same-origin redirect guards, `cargo-deny` RustSec/license/ban checks, and wire-parser fuzz targets.
- **Verification:** GitHub Actions CI covering static analysis, 12 single-protocol isolation checks, full headless GTK4 Xvfb + AT-SPI2 test suite, and a 4-profile headless desktop portability matrix (`sway`, `kwin`, `x11-hicolor`, `minimal-nogpu-vp8`).
