# Conflux Test Matrix (Protocols, Capabilities, UI & Technical Faults)

Complete verification coverage across all 4 supported conferencing protocols (**SfB 2019**, **BigBlueButton 3.0 SFU**, **BigBlueButton 4.0 LiveKit**, and **Standalone LiveKit**) after closing all identified test gaps.

### Legend
- **✅ Core** — Automated unit / mock-server Rust integration test (`cargo test --workspace`)
- **🖥️ UI** — Real headless GTK4 desktop binary (`conflux` via isolated `HeadlessDisplay`)
- **🐳 Live** — Real local Docker BBB 3.0 (`v3.0.39`) / BBB 4.0 (`v4.0.3`) + Official Chrome HTML5 Webclient (`./docker/bbb-ctl.sh`)
- **—** — Capability not supported by protocol (`Capabilities::<flag> == false`)

---

## 1. Protocol Capabilities Matrix

| Feature / Capability | SfB 2019 | BBB 3.0 (SFU) | BBB 4.0 (LiveKit) | Standalone LiveKit | Primary Test Locations |
|---|---|---|---|---|---|
| URL Detection & Auto-Routing | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI | `conflux-sfb`, `conflux-bbb`, `conflux-livekit`, `ui_e2e.rs` |
| Server Version & Bridge Detection | ✅ Core | ✅ Core · 🐳 Live | ✅ Core · 🐳 Live | ✅ Core | `version.rs`, `bbb_e2e.rs`, `bbb_backend.rs` |
| Join & Waiting Room / Lobby | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI | `e2e_meeting.rs`, `bbb_e2e.rs`, `ui_e2e.rs`, `verify-conflux-ui-live.mjs` |
| Audio Send/Recv + Mute/Unmute | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI | `e2e_meeting.rs`, `live_bbb_multiparty.rs`, `ui_e2e.rs`, `verify-conflux-ui-live.mjs` |
| Speaker Mute & Device Hot-Switch | 🖥️ UI | 🖥️ UI (shared WebRTC) | 🖥️ UI | 🖥️ UI | `ui_e2e.rs` (`headless_gtk4_ui_bbb_40_livekit_media_e2e`, `headless_gtk4_ui_standalone_livekit_e2e`) |
| Video Send/Recv + PiP Preview | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI | `ui_e2e.rs`, `verify-conflux-interop.mjs`, `verify-conflux-ui-live.mjs` |
| Video Cam `OFF → ON` Cycling | ✅ Core | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI | `e2e_meeting.rs`, `live_bbb_multiparty.rs`, `verify-conflux-ui-live.mjs`, `resilience_faults.rs` |
| Automatic Video Quality Adaptation (BWE / RTCP Loss / REMB / VSR) | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI | `quality.rs`, `webrtc.rs` (40% UDP loss proxy), `conflux-media/src/lib.rs` (encrypted SRTCP RR/REMB), `ui_e2e.rs` (all 4 protocols) |
| Adapted Video Decoded on Remote End (Baseline → Degraded → Recovered) | ✅ Core · 🖥️ UI (`avdec_h264`) | ✅ Core (`vp8dec` non-black RGBA) | ✅ Core (`vp8dec` non-black RGBA) | ✅ Core (`vp8dec` non-black RGBA) | `sfb_srtp_video_adapts_x264_bitrate_on_encrypted_rtcp_loss_remb_and_vsr`, `webrtc_bwe_adapts_vp8_encoder_bitrate_under_packet_loss_and_recovers`, `headless_gtk4_ui_media_e2e_9_streams_and_screenshare` |
| Full-Round Quality Recovery (Good → Degraded → High Quality) | ✅ Core · 🖥️ UI (RR & REMB) | ✅ Core · 🖥️ UI (`str0m` TWCC/BWE) | ✅ Core · 🖥️ UI (`str0m` TWCC/BWE) | ✅ Core · 🖥️ UI (`str0m` TWCC/BWE) | `webrtc_bwe_adapts_vp8_encoder_bitrate_under_packet_loss_and_recovers`, `sfb_srtp_video_adapts_x264_bitrate_on_encrypted_rtcp_loss_remb_and_vsr`, `ui_e2e.rs` (all 4 protocols) |
| Audio DSP: AI Studio (DeepFilterNet3 Default) / AI Fast (RNNoise) / WebRTC AEC3 & AGC | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI | `audio_dsp.rs` (far-end Opus E2E + SNR), `ui_e2e.rs` (all 4 protocols) |
| PipeWire Virtual AEC / EasyEffects Double-Processing Auto-Bypass | ✅ Core | ✅ Core (shared) | ✅ Core (shared) | ✅ Core (shared) | `audio_dsp.rs` (`detects_external_pipewire_processed_sources`, `e2e_gstreamer_audio_dsp_pipeline_runs_deepfilternet3_default_and_hot_switches`) |
| Guided-Filter Background Blur (Halo-Free) & Virtual Backgrounds | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI | `effects.rs` (Guided Filter + anti-halo + VP8 E2E), `ui_e2e.rs` (all 4 protocols), `ui_snapshots.rs` |
| Screen Share Send (w/ & w/o Cam) | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI | `e2e_meeting.rs`, `live_bbb_multiparty.rs`, `verify-conflux-ui-live.mjs`, `ui_e2e.rs` |
| Simultaneous Webcam + Screen Share | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI | `webrtc.rs` (`webrtc_dual_video_transceivers_send_camera_and_screenshare_concurrently`), `ui_e2e.rs` (all 4 protocols) |
| Presenter Companion Window (Strip/Speaker + Controls) | 🖥️ UI | 🖥️ UI | 🖥️ UI | 🖥️ UI | `presenter_window.rs`, `ui_e2e.rs` (all 4 protocols), `ui_snapshots.rs` (`13_presenter_companion.png`) |
| Screen Share Receive & Render | ✅ Core · 🖥️ UI | ✅ Core · 🐳 Live | ✅ Core · 🐳 Live | ✅ Core (shared LiveKit) | `rdp_sharer.rs`, `ui_e2e.rs`, `verify-conflux-interop.mjs`, `live_bbb_multiparty.rs` |
| Cam Restore After Screen Share | ✅ Core | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI | `e2e_meeting.rs`, `live_bbb_multiparty.rs`, `verify-conflux-ui-live.mjs`, `resilience_faults.rs` |
| Multi-Party (3–9 Concurrent Streams) | ✅ Core · 🖥️ UI | 🐳 Live (4-way mixed) | 🐳 Live (4-way mixed) | ✅ Core (3 remote) | `ui_e2e.rs` (9 streams), `verify-conflux-multiparty.mjs`, `resilience_faults.rs` |
| Mid-Call Leave + Late Joiner | ✅ Core | 🐳 Live | 🐳 Live | ✅ Core (LiveKit events) | `e2e_meeting.rs`, `live_bbb_multiparty.rs` (Scenario S6) |
| Public Chat (UTF-8, Emoji, Linkify) | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI · 🐳 Live | — (hidden in 🖥️ UI) | `e2e_meeting.rs`, `live_bbb_capabilities.rs`, `verify-conflux-ui-live.mjs`, `chat.rs` |
| Typing Indicator (Send & Recv) | ✅ Core · 🖥️ UI | ✅ Core · 🐳 Live | ✅ Core · 🐳 Live | — (hidden in 🖥️ UI) | `e2e_meeting.rs`, `live_bbb_capabilities.rs` |
| Raise / Lower Hand | — | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI · 🐳 Live | — (hidden in 🖥️ UI) | `bbb_e2e.rs`, `live_bbb_capabilities.rs`, `ui_e2e.rs`, `verify-conflux-ui-live.mjs` |
| Read-Only Whiteboard & Slides | — | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI | — (hidden in 🖥️ UI) | `bbb_e2e.rs`, `whiteboard.rs`, `ui_e2e.rs` |
| Whiteboard Zoom `150%→100%` & Hide Toggle | — | 🖥️ UI | 🖥️ UI | — | `ui_e2e.rs` (`headless_gtk4_ui_bbb_30_whiteboard_and_breakouts_e2e`) |
| Breakout Rooms (Create / Countdown / Join / Return+Cam / Broadcast / Close) | — | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI · 🐳 Live | — (hidden in 🖥️ UI) | `bbb_e2e.rs`, `bbb_backend.rs`, `ui_e2e.rs`, `live_bbb_capabilities.rs` |
| Live Polls (Create / Vote / Tally / Publish / Cancel) | — | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI · 🐳 Live | — (hidden in 🖥️ UI) | `ui_e2e.rs`, `live_bbb_capabilities.rs` |
| Roster Duplicate Deduplication | ✅ Core | ✅ Core · 🐳 Live | ✅ Core · 🐳 Live | ✅ Core | `resilience_faults.rs`, `live_bbb_capabilities.rs` |
| Clean Leave & Zero Server-Log Warnings | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI · 🐳 Live | ✅ Core · 🖥️ UI | `verify-conflux-multiparty.mjs`, `verify-conflux-ui-live.mjs`, `live_bbb_capabilities.rs` |
| Accessibility (AT-SPI2 Tree) | 🖥️ UI | 🖥️ UI (shared) | 🖥️ UI (shared) | 🖥️ UI (shared) | `atspi_smoke.rs` |
| Internationalization (`en`, `de`, `fr`, `es`, `it`, `pt`, `nl`, `pl`) | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI (shared) | ✅ Core · 🖥️ UI (shared) | ✅ Core · 🖥️ UI (shared) | `i18n.rs` (100% key/placeholder parity), `ui_e2e.rs` (`headless_gtk4_ui_i18n_localized_labels_e2e`) |

---

## 2. Technical Problems & Fault-Resilience Matrix

| Technical Fault / Edge Case | SfB 2019 | BBB 3.0 (SFU) | BBB 4.0 (LiveKit) | Standalone LiveKit | Test Name |
|---|---|---|---|---|---|
| Unreachable Server / Connection Refused | ✅ Core | ✅ Core · 🖥️ UI | ✅ Core · 🖥️ UI | ✅ Core | `unreachable_server_fails_cleanly_across_all_protocols`, `headless_gtk4_ui_fault_recovery_e2e` |
| Malformed URL / Missing Token | ✅ Core | ✅ Core | ✅ Core | ✅ Core | `malformed_urls_and_missing_tokens_rejected_cleanly` |
| Legacy Unsupported Server (BBB 2.x) | — | ✅ Core | ✅ Core | — | `bbb_30_livekit_token_fallback_and_legacy_2x_rejection` |
| Lobby / Waiting Room Denial (Core) | ✅ Core | ✅ Core | ✅ Core | — | `mock_server_can_simulate_lobby_denial`, `bbb_30_waiting_room_denial`, `bbb_40_waiting_room_denial_transitions_to_denied_state` |
| Lobby Denial & Unreachable Recovery (Real GTK4 UI) | 🖥️ UI (shared) | 🖥️ UI (shared) | 🖥️ UI | 🖥️ UI (shared) | `headless_gtk4_ui_fault_recovery_e2e` |
| Mid-Call Signaling WS Drop + Auto-Reconnect | ✅ Core (abrupt drop) | ✅ Core (GraphQL) | ✅ Core (GraphQL + LiveKit) | ✅ Core | `sfb_mid_call_leave_late_joiner_and_abrupt_server_drop`, `bbb_graphql_interrupt_reconnects_and_v4_breakouts_use_seconds_schema`, `bbb_40_livekit_mid_call_ws_drop_reconnects_automatically`, `automatically_reconnects_after_transient_ws_drop` |
| Server-Initiated Kick / `Leave` Frame (No Reconnect Loop) | ✅ Core (server drop) | ✅ Core | ✅ Core (shared LiveKit) | ✅ Core | `livekit_server_initiated_kick_stops_without_infinite_reconnect` |
| Server-Initiated Screen Share Interrupt & Force-Mute Recovery | — | ✅ Core (`stopSharing`) | ✅ Core (`TrackUnpublished` + `Mute`) | ✅ Core (shared LiveKit) | `bbb_30_server_initiated_screenshare_interrupt_recovers_cleanly`, `bbb_40_livekit_server_screenshare_interrupt_and_force_mute_recover_cleanly` |
| Media Server Outage → Graceful Degradation | — | ✅ Core (Audio SFU → Video/SS) | ✅ Core (LiveKit 503 → GraphQL Chat/Controls) | ✅ Core (unreachable) | `bbb_30_sfu_audio_failure_degrades_gracefully_to_video_and_screenshare`, `bbb_40_livekit_media_failure_keeps_graphql_chat_and_controls_alive` |
| Non-`sha-256` DTLS Fingerprints (`sha-1`/`224`/`384`/`512`) | — | ✅ Core | ✅ Core | ✅ Core | `webrtc_accepts_non_sha256_dtls_fingerprints_and_rejects_malformed_sdp` |
| Malformed / Truncated Remote SDP Rejection | ✅ Core | ✅ Core | ✅ Core | ✅ Core | `webrtc_accepts_non_sha256_dtls_fingerprints_and_rejects_malformed_sdp` |
| Rapid Duplicate Toggles & Idempotent Double Leave | ✅ Core | ✅ Core | ✅ Core | ✅ Core | `rapid_idempotent_media_toggles_and_double_leave_do_not_deadlock`, `sfb_camera_toggle_screenshare_recovery_and_double_leave`, `standalone_livekit_screenshare_cam_toggle_and_multi_participant` |
| HTTP 500 / 401 Server Fault Handling | ✅ Core | ✅ Core | ✅ Core | ✅ Core | `http_500_and_401_server_faults_handled_cleanly` |
| Corrupted / Partial User Settings JSON Recovery | ✅ Core | ✅ Core (shared) | ✅ Core (shared) | ✅ Core (shared) | `handles_partial_unknown_and_corrupted_json_gracefully` |
| Severe Packet Loss / Bandwidth Congestion → Auto Bitrate Backoff & Full-Round Recovery to High (Remote Decoded) | ✅ Core · 🖥️ UI (SRTCP RR/REMB + `avdec_h264`) | ✅ Core · 🖥️ UI (`str0m` TWCC/BWE + `vp8dec`) | ✅ Core · 🖥️ UI (`str0m` TWCC/BWE + `vp8dec`) | ✅ Core · 🖥️ UI (`str0m` TWCC/BWE + `vp8dec`) | `webrtc_bwe_adapts_vp8_encoder_bitrate_under_packet_loss_and_recovers`, `sfb_srtp_video_adapts_x264_bitrate_on_encrypted_rtcp_loss_remb_and_vsr`, `ui_e2e.rs` (all 4 protocols) |
| Pango / HTML Injection in Chat Messages | ✅ Core | ✅ Core · 🐳 Live | ✅ Core · 🐳 Live | — | `linkifies_balanced_parens_emails_multiline_and_blocks_pango_injection`, `live_bbb_capabilities_suite` |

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
```
