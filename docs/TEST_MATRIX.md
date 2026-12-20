# Conflux Test Matrix (Protocols, Capabilities, UI & Technical Faults)

Complete verification coverage across all 5 supported conferencing protocols (**SfB 2019**, **BigBlueButton 3.0 SFU**, **BigBlueButton 4.0 LiveKit**, **Standalone LiveKit**, and **Cisco Meeting Server Web Bridge 3**) after closing all identified test gaps.

### Legend
- **✅ Core** — Automated unit / mock-server Rust integration test (`cargo test --workspace`)
- **🖥️ UI** — Real headless GTK4 desktop binary (`conflux` via isolated `HeadlessDisplay`)
- **🐳 Live** — Real local Docker BBB 3.0 (`v3.0.39`) / BBB 4.0 (`v4.0.3`) + Official Chrome HTML5 Webclient (`./docker/bbb-ctl.sh`), or live public CMS Web Bridge 3 room (`live_cms_av`, `#[ignore]`)
- **—** — Capability not supported by protocol (`Capabilities::<flag> == false`)

---

## 1. Protocol Capabilities Matrix

| Feature / Capability | SfB 2019 | BBB 3.0 (SFU) | BBB 4.0 (LiveKit) | Standalone LiveKit | Cisco Meeting Server (WB3) | Primary Test Locations |
|---|---|---|---|---|---|---|
| URL Detection & Auto-Routing | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI · 🐳 Live | `conflux-sfb`, `conflux-bbb`, `conflux-livekit`, `conflux-cms`, `ui_e2e.rs` |
| Server Version & Bridge Detection | ✅ Core | ✅ Core · 🐳 Live | ✅ Core · 🐳 Live | ✅ Core | ✅ Core · 🐳 Live (`/api/configuration`) | `version.rs`, `bbb_e2e.rs`, `cms_e2e.rs`, `cms_backend.rs` |
| Join & Waiting Room / Lobby | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI · 🐳 Live | `e2e_meeting.rs`, `bbb_e2e.rs`, `cms_e2e.rs`, `ui_e2e.rs` |
| Audio Send/Recv + Mute/Unmute | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI · 🐳 Live | `e2e_meeting.rs`, `live_bbb_multiparty.rs`, `live_cms_av.rs`, `ui_e2e.rs` |
| Speaker Mute & Device Hot-Switch | 🖥️ UI | 🖥️ UI (shared WebRTC) | 🖥️ UI | 🖥️ UI | 🖥️ UI (shared WebRTC) | `ui_e2e.rs` (`headless_gtk4_ui_bbb_40_livekit_media_e2e`, `headless_gtk4_ui_standalone_livekit_e2e`, `headless_gtk4_ui_cms_e2e`) |
| Video Send/Recv + PiP Preview | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI · 🐳 Live | `ui_e2e.rs`, `cms_backend.rs`, `live_cms_av.rs`, `verify-conflux-ui-live.mjs` |
| GPU Hardware Video Acceleration (VA-API / NVENC / V4L2 / VideoToolbox / D3D11 + CPU Fallback) | ✅ Core · 🖥️ UI (H.264 enc/dec) | ✅ Core · 🖥️ UI (H.264/VP9/VP8 dec; HW H.264/VP8 enc when negotiated) | ✅ Core · 🖥️ UI (H.264/VP9/AV1/VP8 dec; HW H.264/VP8 enc when negotiated) | ✅ Core · 🖥️ UI (H.264/VP9/AV1/VP8 enc/dec) | ✅ Core · 🖥️ UI · 🐳 Live (`vah264enc` + `vah264dec` verified live!) | `hwaccel.rs`, `srtp_transport.rs`, `webrtc.rs`, `webrtc_media.rs` |
| Multi-Codec Negotiation (H.264 / VP8 / VP9) & Simulcast (`a=rid` / `a=simulcast`) | — (H.264 / `X-H264UC`) | ✅ Core (H.264 ↔ VP8 fallback) | ✅ Core (H.264 ↔ VP8 fallback + Simulcast) | ✅ Core (H.264 ↔ VP8 fallback + Simulcast) | ✅ Core · 🐳 Live (H.264 Constrained Baseline + VP8 fallback) | `webrtc.rs` (`webrtc_h264_*`, `webrtc_simulcast_*`) |
| Configurable Keyboard Shortcuts & Push-to-Talk | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI (shared) | ✅ Core · 🖥️ UI (shared) | ✅ Core · 🖥️ UI (shared) | ✅ Core · 🖥️ UI (shared) | `shortcuts.rs`, `config.rs`, `app.rs` (`--self-test`) |
| Configurable Sound & Desktop Notifications (Per-Event + Focus Guard) | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI (shared) | ✅ Core · 🖥️ UI (shared) | ✅ Core · 🖥️ UI (shared) | ✅ Core · 🖥️ UI (shared) | `audio.rs`, `config.rs`, `app.rs` (`--self-test`) |
| Corporate Firewall Traversal (TURN-UDP / TURN-TCP / TURN-TLS `turns:` 443) | ✅ Core (MRAS `[MS-TURN]`) | ✅ Core (`/api/stuns` + RFC 5766) | ✅ Core (`ice_servers` + RFC 5766) | ✅ Core (`ice_servers` + RFC 5766) | ✅ Core (`turnServers` + RFC 5766) | `turn.rs`, `webrtc.rs` (`webrtc_dtls_srtp_connects_and_exchanges_media_strictly_over_turn_tcp_relay`) |
| Video Cam `OFF → ON` Cycling | ✅ Core | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI · 🐳 Live | `e2e_meeting.rs`, `live_bbb_multiparty.rs`, `resilience_faults.rs`, `ui_e2e.rs` |
| Automatic Video Quality Adaptation (BWE / RTCP Loss / REMB / VSR) | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI · 🐳 Live (REMB) | `quality.rs`, `webrtc.rs`, `conflux-media/src/lib.rs`, `ui_e2e.rs` (all 5 protocols) |
| Adapted Video Decoded on Remote End (Baseline → Degraded → Recovered) | ✅ Core · 🖥️ UI (`avdec_h264`) | ✅ Core (`vp8dec` non-black RGBA) | ✅ Core (`vp8dec` non-black RGBA) | ✅ Core (`vp8dec` non-black RGBA) | ✅ Core (`vp8dec` shared WebRTC) | `sfb_srtp_video_adapts_x264_bitrate_on_encrypted_rtcp_loss_remb_and_vsr`, `webrtc_bwe_adapts_vp8_encoder_bitrate_under_packet_loss_and_recovers` |
| Full-Round Quality Recovery (Good → Degraded → High Quality) | ✅ Core · 🖥️ UI (RR & REMB) | ✅ Core · 🖥️ UI (`str0m` TWCC/BWE) | ✅ Core · 🖥️ UI (`str0m` TWCC/BWE) | ✅ Core · 🖥️ UI (`str0m` TWCC/BWE) | ✅ Core · 🖥️ UI (`str0m` TWCC/BWE) | `webrtc_bwe_adapts_vp8_encoder_bitrate_under_packet_loss_and_recovers`, `ui_e2e.rs` (all 5 protocols) |
| Audio DSP: AI Studio (DeepFilterNet3 Default) / AI Fast (RNNoise) / WebRTC AEC3 & AGC | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI | `audio_dsp.rs` (far-end Opus E2E + SNR), `ui_e2e.rs` (all 5 protocols) |
| PipeWire Virtual AEC / EasyEffects Double-Processing Auto-Bypass | ✅ Core | ✅ Core (shared) | ✅ Core (shared) | ✅ Core (shared) | ✅ Core (shared) | `audio_dsp.rs` (`detects_external_pipewire_processed_sources`) |
| Guided-Filter Background Blur (Halo-Free) & Virtual Backgrounds | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI | `effects.rs`, `ui_e2e.rs` (all 5 protocols), `ui_snapshots.rs` |
| Screen Share Send (w/ & w/o Cam) | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI · 🐳 Live (`Extended` transceiver) | `e2e_meeting.rs`, `cms_backend.rs`, `ui_e2e.rs` |
| Screen Share Audio (PipeWire/WASAPI2 System Audio, Post-DSP / Dedicated Track, Continues While Mic Muted + Live Presenter Toggle) | ✅ Core · 🖥️ UI (post-DSP G.722 SRTP mix) | ✅ Core · 🖥️ UI · 🐳 Live (`hasAudio: true` SFU `m=audio` + fallback) | ✅ Core · 🖥️ UI · 🐳 Live (`ScreenShareAudio` stereo 96 kbps Opus track) | ✅ Core · 🖥️ UI (`ScreenShareAudio` stereo 96 kbps Opus track) | ✅ Core · 🖥️ UI · 🐳 Live (post-DSP Opus mix + MCU mute guard) | `screen_audio.rs`, `webrtc.rs`, `livekit_backend.rs`, `bbb_backend.rs`, `ui_e2e.rs` (all 5), `verify-conflux-ui-live.mjs` |
| Simultaneous Webcam + Screen Share | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI · 🐳 Live | `webrtc.rs`, `cms_backend.rs`, `ui_e2e.rs` (all 5 protocols) |
| Presenter Companion Window (Strip/Speaker + Mic/Cam/Screen-Audio/Chat/Stop Controls) | 🖥️ UI | 🖥️ UI | 🖥️ UI | 🖥️ UI | 🖥️ UI | `presenter_window.rs`, `ui_e2e.rs` (all 5 protocols), `13_presenter_companion.png` |
| Screen Share Receive & Render (Video + Simultaneous Multi-Track Audio RX) | ✅ Core · 🖥️ UI | ✅ Core · 🐳 Live (`hasAudio` viewer) | ✅ Core · 🐳 Live (multi-mid `WebRtcAudioPlayer`) | ✅ Core (shared LiveKit) | ✅ Core · 🖥️ UI · 🐳 Live (`Extended` Presentation tile) | `rdp_sharer.rs`, `cms_backend.rs`, `ui_e2e.rs` |
| Cam Restore After Screen Share | ✅ Core | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI · 🐳 Live | `e2e_meeting.rs`, `resilience_faults.rs`, `ui_e2e.rs` |
| Multi-Party (3–9 Concurrent Streams) | ✅ Core · 🖥️ UI | 🐳 Live (4-way mixed) | 🐳 Live (4-way mixed) | ✅ Core (3 remote) | 🐳 Live (2–4 participants in live room) | `ui_e2e.rs`, `verify-conflux-multiparty.mjs`, `live_cms_av.rs` |
| Mid-Call Leave + Late Joiner | ✅ Core | 🐳 Live | 🐳 Live | ✅ Core (LiveKit events) | ✅ Core · 🐳 Live (`PUT`/`DELETE` participants) | `e2e_meeting.rs`, `live_bbb_multiparty.rs`, `cms_e2e.rs` |
| Public Chat (UTF-8, Emoji, Linkify) | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI · 🐳 Live | — (hidden in 🖥️ UI) | ✅ Core · 🖥️ UI · 🐳 Live (`messageBoard`) | `e2e_meeting.rs`, `cms_e2e.rs`, `ui_e2e.rs`, `chat.rs` |
| Typing Indicator (Send & Recv) | ✅ Core · 🖥️ UI | ✅ Core · 🐳 Live | ✅ Core · 🐳 Live | — (hidden in 🖥️ UI) | — | `e2e_meeting.rs`, `live_bbb_capabilities.rs` |
| Raise / Lower Hand | — | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI · 🐳 Live | — (hidden in 🖥️ UI) | ✅ Core · 🖥️ UI · 🐳 Live (`handStatus`) | `bbb_e2e.rs`, `cms_e2e.rs`, `ui_e2e.rs` |
| Read-Only Whiteboard & Slides | — | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI | — (hidden in 🖥️ UI) | — (hidden in 🖥️ UI) | `bbb_e2e.rs`, `whiteboard.rs`, `ui_e2e.rs` |
| Whiteboard Zoom `150%→100%` & Hide Toggle | — | 🖥️ UI | 🖥️ UI | — | — | `ui_e2e.rs` (`headless_gtk4_ui_bbb_30_whiteboard_and_breakouts_e2e`) |
| Breakout Rooms (Create / Countdown / Join / Return+Cam / Broadcast / Close) | — | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI · 🐳 Live | — (hidden in 🖥️ UI) | — (hidden in 🖥️ UI) | `bbb_e2e.rs`, `bbb_backend.rs`, `ui_e2e.rs`, `live_bbb_capabilities.rs` |
| Live Polls (Create / Vote / Tally / Publish / Cancel) | — | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI · 🐳 Live | — (hidden in 🖥️ UI) | — (hidden in 🖥️ UI) | `ui_e2e.rs`, `live_bbb_capabilities.rs` |
| Roster Duplicate Deduplication | ✅ Core | ✅ Core · 🐳 Live | ✅ Core · 🐳 Live | ✅ Core | ✅ Core (`cms_roster_dedup_...`) | `resilience_faults.rs`, `live_bbb_capabilities.rs`, `cms_backend.rs` |
| Clean Leave & Zero Server-Log Warnings | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI · 🐳 Live | `verify-conflux-ui-live.mjs`, `cms_e2e.rs`, `live_cms_av.rs` |
| Accessibility (AT-SPI2 Tree) | 🖥️ UI | 🖥️ UI (shared) | 🖥️ UI (shared) | 🖥️ UI (shared) | 🖥️ UI (shared) | `atspi_smoke.rs` |
| Internationalization (`en`, `de`, `fr`, `es`, `it`, `pt`, `nl`, `pl`) | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI (shared) | ✅ Core · 🖥️ UI (shared) | ✅ Core · 🖥️ UI (shared) | ✅ Core · 🖥️ UI (shared) | `i18n.rs`, `ui_e2e.rs` (`headless_gtk4_ui_i18n_localized_labels_e2e`) |

---

## 2. Technical Problems & Fault-Resilience Matrix

| Technical Fault / Edge Case | SfB 2019 | BBB 3.0 (SFU) | BBB 4.0 (LiveKit) | Standalone LiveKit | Cisco Meeting Server (WB3) | Test Name |
|---|---|---|---|---|---|---|
| Unreachable Server / Connection Refused | ✅ Core | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI | ✅ Core | ✅ Core · 🖥️ UI | `unreachable_server_fails_cleanly_across_all_protocols`, `cms_unreachable_malformed_and_invalid_passcode_fail_cleanly`, `headless_gtk4_ui_fault_recovery_e2e` |
| Malformed URL / Missing Token / Wrong Passcode or Secret | ✅ Core | ✅ Core | ✅ Core | ✅ Core | ✅ Core (`401` → `Auth`) | `malformed_urls_and_missing_tokens_rejected_cleanly`, `cms_unreachable_malformed_and_invalid_passcode_fail_cleanly` |
| Legacy Unsupported Server (BBB 2.x) | — | ✅ Core | ✅ Core | — | — | `bbb_30_livekit_token_fallback_and_legacy_2x_rejection` |
| Lobby / Waiting Room Denial (Core) | ✅ Core | ✅ Core | ✅ Core | — | ✅ Core (`awaitingActivation` → `Denied`) | `mock_server_can_simulate_lobby_denial`, `bbb_40_waiting_room_denial_transitions_to_denied_state`, `cms_lobby_denial_and_server_kick_stop_cleanly` |
| Lobby Denial & Unreachable Recovery (Real GTK4 UI) | 🖥️ UI (shared) | 🖥️ UI (shared) | 🖥️ UI | 🖥️ UI (shared) | 🖥️ UI | `headless_gtk4_ui_fault_recovery_e2e` |
| Mid-Call Signaling WS Drop + Auto-Reconnect (15s Ping / 35s Dead-Socket Watchdog + ~60s Backoff) | ✅ Core (15-retry UCWA poll) | ✅ Core (GraphQL 15s Ping + 15-retry) | ✅ Core (GraphQL + LiveKit 15s Ping + 15-retry) | ✅ Core (LiveKit 15s Ping + 15-retry) | ✅ Core (`/websockify/` 15s Ping + 15-retry + JWT rejoin) | `bbb_40_livekit_mid_call_ws_drop_reconnects_automatically`, `cms_ws_drop_reconnects_and_server_stops_screenshare_and_double_leave_safe`, `resilience.rs` |
| Periodic Total Network Blackout / ICE Drop → Transparent In-Place Media & Screen Share Recovery | ✅ Core | ✅ Core (lock-free watch + SFU cam/SS rebuild + 3s PLI) | ✅ Core (`ResilientOutboundPump` + Publisher rebuild + 3s PLI) | ✅ Core (`ResilientOutboundPump` + Publisher rebuild + 3s PLI) | ✅ Core (expired-JWT `/api/join` + in-place WebRTC & `Extended` SS rebuild + 3s PLI) | `resilience.rs`, `cms_blackout_expired_jwt_rejoins_and_rebuilds_media_preserving_screenshare` |
| Server-Initiated Kick / `Leave` Frame (No Reconnect Loop) | ✅ Core (server drop) | ✅ Core | ✅ Core (shared LiveKit) | ✅ Core | ✅ Core (`session/end`) | `livekit_server_initiated_kick_stops_without_infinite_reconnect`, `cms_lobby_denial_and_server_kick_stop_cleanly` |
| Server-Initiated Screen Share Interrupt & Force-Mute Recovery | — | ✅ Core (`stopSharing`) | ✅ Core (`TrackUnpublished` + `Mute`) | ✅ Core (shared LiveKit) | ✅ Core (`streams/selection` Extended drop + `audioRemotelyBlocked`) | `bbb_40_livekit_server_screenshare_interrupt_and_force_mute_recover_cleanly`, `cms_ws_drop_reconnects_and_server_stops_screenshare_and_double_leave_safe`, `cms_roster_dedup_force_mute_and_media_outage_degrades_gracefully` |
| Media Server Outage → Graceful Degradation | — | ✅ Core (Audio SFU → Video/SS) | ✅ Core (LiveKit 503 → GraphQL Chat/Controls) | ✅ Core (unreachable) | ✅ Core (malformed SDP → Chat/Hand/Leave stay live) | `bbb_30_sfu_audio_failure_degrades_gracefully_to_video_and_screenshare`, `bbb_40_livekit_media_failure_keeps_graphql_chat_and_controls_alive`, `cms_roster_dedup_force_mute_and_media_outage_degrades_gracefully` |
| Non-`sha-256` DTLS Fingerprints & Acano/CMS SDP Quirks (`RTP/SAVPF`, duplicate `rtpmap`, RSA DTLS cert) | — | ✅ Core | ✅ Core | ✅ Core | ✅ Core · 🐳 Live | `webrtc_accepts_non_sha256_dtls_fingerprints_and_rejects_malformed_sdp`, `normalizes_real_acano_cms_sdp_answer_for_str0m`, `live_cms_av.rs` |
| Malformed / Truncated Remote SDP Rejection | ✅ Core | ✅ Core | ✅ Core | ✅ Core | ✅ Core | `webrtc_accepts_non_sha256_dtls_fingerprints_and_rejects_malformed_sdp` |
| Rapid Duplicate Toggles & Idempotent Double Leave | ✅ Core | ✅ Core | ✅ Core | ✅ Core | ✅ Core | `rapid_idempotent_media_toggles_and_double_leave_do_not_deadlock`, `cms_ws_drop_reconnects_and_server_stops_screenshare_and_double_leave_safe` |
| HTTP 500 / 401 Server Fault Handling | ✅ Core | ✅ Core | ✅ Core | ✅ Core | ✅ Core | `http_500_and_401_server_faults_handled_cleanly`, `cms_unreachable_malformed_and_invalid_passcode_fail_cleanly` |
| Corrupted / Partial User Settings JSON Recovery | ✅ Core | ✅ Core (shared) | ✅ Core (shared) | ✅ Core (shared) | ✅ Core (shared) | `handles_partial_unknown_and_corrupted_json_gracefully` |
| Severe Packet Loss / Bandwidth Congestion → Auto Bitrate Backoff & Full-Round Recovery to High (Remote Decoded) | ✅ Core · 🖥️ UI (SRTCP RR/REMB + `avdec_h264`) | ✅ Core · 🖥️ UI (`str0m` TWCC/BWE + `vp8dec`) | ✅ Core · 🖥️ UI (`str0m` TWCC/BWE + `vp8dec`) | ✅ Core · 🖥️ UI (`str0m` TWCC/BWE + `vp8dec`) | ✅ Core · 🖥️ UI (`str0m` TWCC/BWE + `vp8dec`) | `webrtc_bwe_adapts_vp8_encoder_bitrate_under_packet_loss_and_recovers`, `ui_e2e.rs` (all 5 protocols) |
| Pango / HTML Injection in Chat Messages | ✅ Core | ✅ Core · 🐳 Live | ✅ Core · 🐳 Live | — | ✅ Core (shared `chat.rs`) | `linkifies_balanced_parens_emails_multiline_and_blocks_pango_injection`, `live_bbb_capabilities_suite` |

---

## 3. Running All Suites

```bash
# 1. All automated unit, mock-server, fault-resilience, AT-SPI2, and headless GTK4 UI tests
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace -- --test-threads=1

# 2. Local Docker BBB 3.0 & BBB 4.0 live suites (start stacks once with `./docker/bbb-ctl.sh up all`)
./docker/bbb-ctl.sh verify all        # Official BBB HTML5 webclient sanity check
./docker/bbb-ctl.sh interop all       # Bidirectional pixel/audio Conflux <-> Browser interop
./docker/bbb-ctl.sh multiparty all    # 3-4 peer media toggle matrix + 4-way mixed Browser+Rust
./docker/bbb-ctl.sh ui-live all       # REAL headless GTK4 desktop UI <-> Official BBB Browser
./docker/bbb-ctl.sh capabilities all  # Live Chat, Typing, Hand, Polls, Breakouts & Roster dedup

# 3. Optional live Cisco Meeting Server Web Bridge 3 A/V test (pass your own CMS join URL)
CONFLUX_LIVE_CMS_URL="https://<host>/en-US/meeting/<id>?passcode=<passcode>" \
  cargo test -p conflux-core --test live_cms_av -- --ignored --nocapture
```
