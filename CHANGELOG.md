# Changelog — Conflux

All notable changes to Conflux are documented in this file.

## [0.1.0] - 2026-12-18

### Added
- **Protocol (`conflux-sfb`):**
  - Skype for Business Server 2019 Join Launcher HTML / `escapedXML` parser and `meet.` / `lync15:` / `sfb:` URL normalization.
  - UCWA 2.0 anonymous meeting join, lobby state machine, event long-polling with exponential backoff & auto-recovery, roster & `participantVideo` MSI discovery, bidirectional UTF-8 chat, and typing indicators (`setIsTyping` / `participantIsTyping`).
  - Native `libnice` (`OC2007R2`) ICE + `[MS-TURN]` MRAS relay + `[MS-SDPEXT]` 4-channel multiplexed Gallery View SDP + `[MS-RTP]` VSR + RFC 4571 ICE-TCP SRTP `x-data` for RDP application sharing.
- **Media (`conflux-media`):**
  - Cross-platform GStreamer audio/video/screen-capture selectors (Linux PipeWire/V4L2/Wayland Portal, macOS CoreAudio/AVFoundation, Windows WASAPI2/MediaFoundation/D3D11).
  - Full-duplex encrypted G.722 audio with WebRTC AEC/NS (`webrtcdsp`), real-time PCM RMS active-speaker detection, and multi-SSRC `X-H264UC` video demuxing.
  - Pure-Rust `ironrdp` inbound screen-share viewer and outbound 16bpp RGB565 Interleaved RLE screen sharer.
  - Embedded MediaPipe Selfie Segmentation (`tract-onnx`) AI background blur (`Soft Blur`, `Strong Blur`), built-in virtual background presets (`Modern Office`, `Warm Studio`, `Minimal Gradient`), and custom PNG/JPEG/WebP virtual backgrounds.
  - Runtime GStreamer plugin diagnostics (`check_runtime_plugins()`).
- **Orchestration (`conflux-core`):**
  - Headless A/V negotiation, `[MS-RTP]` VSR loop, and ICE-TCP `x-data` RDP session orchestrator shared by `conflux-ui` and `conflux-cli`.
- **Desktop UI (`conflux-ui`):**
  - Native GTK4 client with Pre-Join "Green Room", 5 switchable layouts (`Gallery`, `Speaker`, `Gallery at Top`, resizable `Side-by-Side`, `Focus`), multi-pin spotlight, dual-monitor screen-share pop-out, zoom/pan, collapsible Chat/People drawer with `linkify` links & native emoji chooser, keyboard shortcuts (`Space` Push-to-Talk, `F11` fullscreen), XDG settings persistence (`directories`), and automated 8-screen UI snapshot tests.
- **Packaging & CI:**
  - Freedesktop `.desktop` entry (`lync15://` & `sfb://` handlers), SVG app icon, `packaging/install-desktop.sh`, `cargo-deb` metadata, and GitHub Actions CI & Release workflows.
