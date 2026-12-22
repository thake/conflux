# Local Minimal BigBlueButton 3.0 & 4.0 Docker Test Stacks

Minimal, rootless-Podman & Docker Compose installations of **BigBlueButton 3.0 (`v3.0.44` via `thake/bbb-docker-*`; `v3.0.40`–`v3.0.44` selectable via `BBB3_TAG`/`BBB3_FS_TAG`)** and **BigBlueButton 4.0 (`v4.0.3`)** designed for local Conflux integration testing.

Both stacks can run **simultaneously** on isolated subnets and unprivileged ports:

| Stack | BBB Version | Media Stack | HTTPS Endpoint | Subnet | Media UDP Range | Typical RAM |
|-------|-------------|-------------|----------------|--------|-----------------|-------------|
| `bbb3` | `v3.0.44` | FreeSWITCH `v1.11.5` + `bbb-webrtc-sfu` (1 mediasoup worker) | `https://localhost:8443` | `10.7.7.0/24` | `24577-24636/udp` | ~2.0 GiB |
| `bbb4` | `v4.0.3` | LiveKit `v1.13.11` + `bbb-webrtc-sfu` (LiveKit-only) | `https://localhost:9443` | `10.7.4.0/24` | `25000-25059/udp` | ~1.8 GiB |

## Resource Minimization

The following non-essential services are omitted from both stacks:
- Greenlight, Collabora, Etherpad / `bbb-pads` / `bbb-shared-notes-server`
- Coturn, Recordings / `bbb-webrtc-recorder`, Webhooks, Prometheus exporter, Periodic
- `bbb-export-annotations`, and (on BBB 4.0) FreeSWITCH / `livekit-sip`
- Mediasoup on BBB 3.0 is pinned to **1 worker** (`dedicatedMediaTypeWorkers: 0`), Postgres uses `tmpfs`, Redis disables RDB/AOF persistence, and JVM heaps are capped.

## Quick Start

```bash
# Start one or both stacks (auto-generates local TLS CA in docker/certs/ and detects host ICE IP)
./docker/bbb-ctl.sh up v3
./docker/bbb-ctl.sh up v4
./docker/bbb-ctl.sh up all

# Verify official BBB HTML5 webclients end-to-end (Publisher + Receiver: Opus audio, VP8 webcam, VP8 screen share)
./docker/bbb-ctl.sh verify all

# Verify bidirectional Conflux Rust <-> Official BBB HTML5 Webclient pixel-accurate audio/video/screenshare interop
./docker/bbb-ctl.sh interop all

# Run the multi-participant & media-toggle suite (6 Rust toggle/late-join scenarios + 4-way mixed Browser x2 + Rust x2)
./docker/bbb-ctl.sh multiparty all

# Run the REAL headless GTK4 desktop UI live interop test against official BBB HTML5 Browser (v3 & v4)
./docker/bbb-ctl.sh ui-live all

# Run live BBB 3.0 & BBB 4.0 protocol capabilities tests (chat, typing, raise hand, polls, breakouts, roster dedup)
./docker/bbb-ctl.sh capabilities all

# Run Conflux's live Rust integration tests against both local Docker stacks
./docker/bbb-ctl.sh test all

# Generate a signed join URL (auto-creates the meeting)
./docker/bbb-ctl.sh create-join v3 my-room "Alice" MODERATOR
./docker/bbb-ctl.sh create-join v4 my-room "Alice" MODERATOR

# Check status / stop and clean up ephemeral volumes
./docker/bbb-ctl.sh status
./docker/bbb-ctl.sh down all
```

## Notes for Local TLS & Non-443 Ports

- `./docker/bbb-ctl.sh` generates a local CA (`docker/certs/ca.crt`) and leaf cert for `localhost`, `127.0.0.1`, and the host LAN IP. Pass `SSL_CERT_FILE=$PWD/docker/certs/ca.crt` when running Conflux or `curl --cacert docker/certs/ca.crt`.
- Upstream BBB HTML5 bundles use `window.location.hostname` (dropping non-443 ports) in `BBBWebApi.buildURL` and LiveKit fallback URLs, and nginx forwards `Host: $host` without the port to `bbb-graphql-middleware`. `docker/shared/99-fix-nonstandard-port.sh` patches both on nginx startup so `https://localhost:8443` and `https://localhost:9443` work natively without root privileges.
