# Canonical Conflux developer & AI-agent workflows (`just <recipe>`).
# Equivalent targets are also provided in `Makefile`.

set export
CARGO_BUILD_JOBS := env_var_or_default("CARGO_BUILD_JOBS", "2")
CARGO_TARGET_DIR := env_var_or_default("CARGO_TARGET_DIR", "target")
BINDIR := env_var_or_default("BINDIR", env_var("HOME") + "/.local/bin")

default:
    @just --list

# File-size ratchet (950 LOC default cap for new Rust files)
size-check:
    python3 scripts/check_file_sizes.py

# Static architectural boundary guard (protocol isolation, pure crates, portable icons)
boundary-check:
    python3 scripts/check_boundaries.py

# Fast inner-loop static checks (~15 s): size, boundaries, privacy, rustfmt, workspace Clippy
check-fast: size-check boundary-check privacy-scan
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets -- -D warnings

# Full static verification: check-fast + all 19 standalone & single-protocol isolation checks
check: check-fast
    cargo check -p conflux-core --all-targets
    cargo check -p conflux-sfb --all-targets
    cargo check -p conflux-bbb --all-targets
    cargo check -p conflux-livekit --all-targets
    cargo check -p conflux-cms --all-targets
    cargo check -p conflux-jitsi --all-targets
    cargo check -p conflux-matrix --all-targets
    RUSTFLAGS="-D warnings" cargo check -p conflux-cli --no-default-features --features protocol-sfb
    RUSTFLAGS="-D warnings" cargo check -p conflux-cli --no-default-features --features protocol-bbb
    RUSTFLAGS="-D warnings" cargo check -p conflux-cli --no-default-features --features protocol-livekit
    RUSTFLAGS="-D warnings" cargo check -p conflux-cli --no-default-features --features protocol-cms
    RUSTFLAGS="-D warnings" cargo check -p conflux-cli --no-default-features --features protocol-jitsi
    RUSTFLAGS="-D warnings" cargo check -p conflux-cli --no-default-features --features protocol-matrix
    RUSTFLAGS="-D warnings" cargo check -p conflux-ui --no-default-features --features protocol-sfb
    RUSTFLAGS="-D warnings" cargo check -p conflux-ui --no-default-features --features protocol-bbb
    RUSTFLAGS="-D warnings" cargo check -p conflux-ui --no-default-features --features protocol-livekit
    RUSTFLAGS="-D warnings" cargo check -p conflux-ui --no-default-features --features protocol-cms
    RUSTFLAGS="-D warnings" cargo check -p conflux-ui --no-default-features --features protocol-jitsi
    RUSTFLAGS="-D warnings" cargo check -p conflux-ui --no-default-features --features protocol-matrix

# Auto-format all crates
fmt:
    cargo fmt --all

# Fast unit tests (UI lib + pure protocol crates, no GTK/Xvfb launch)
test-fast:
    cargo test -p conflux-ui --lib
    cargo test --lib -- --test-threads=2

# Wire-parity & anti-leak unit tests across all audited protocols
test-parity:
    cargo test -p conflux-common --lib
    cargo test -p conflux-rtc --lib rewrites_str0m_origin_and_unspecified_ip_to_chrome_rfc8829_origin
    cargo test -p conflux-bbb --lib bbb_join_subscribes_conn_status_tracelog_and_initial_chat_last_seen
    cargo test -p conflux-bbb --lib connection_alive_tracelog_is_never_null_and_parses_real_app_rtt
    cargo test -p conflux-jitsi --lib jitsi_presence_and_disco_align_with_jitsi_meet_without_conflux_identifiers
    cargo test -p conflux-jitsi --lib jingle_offer_forces_active_dtls_answer_and_uses_muc_endpoint_id_for_sources
    cargo test -p conflux-jitsi --lib parse_jingle_iq_decodes_jicofo_json_encoded_sources_and_data_content
    cargo test -p conflux-livekit --lib livekit_ws_upgrade_uses_browser_headers_and_js_sdk_params_and_audio_features
    cargo test -p conflux-matrix --lib matrix_client_aligns_guest_identity_headers_call_member_schema_and_sync_with_element_call
    cargo test -p conflux-cms --lib cms_client_aligns_http_ws_headers_key_order_cookie_priming_and_close_frame_with_chrome
    cargo test -p conflux-sfb --lib sfb_client_aligns_launcher_and_ucwa_headers_caches_probe_and_avoids_brand_leaks
    cargo test -p conflux-sfb --lib sfb_client_falls_back_to_soap_webticket_ucwa_v1_when_oauth_is_blocked_with_403
    cargo test -p conflux-sfb --lib client::security_tests
    cargo test -p conflux-livekit --lib livekit_simulcast_publish_aligns_sdp_and_add_track_codec_with_hw_plan
    cargo test -p conflux-cms --lib prepares_cms_sdp_offer_single_ssrc_and_reoffer_version

# Core + protocol adapter unit tests + resilience fault tests
test-core:
    cargo test -p conflux-core -p conflux-sfb -p conflux-bbb -p conflux-livekit -p conflux-cms -p conflux-jitsi -p conflux-matrix --lib -- --test-threads=4
    cargo test -p conflux-cli --test resilience_faults -- --test-threads=2

# Targeted or full headless GTK4 UX regression suite (e.g. `just test-ux R22.3`)
test-ux filter="":
    CONFLUX_UX_FILTER={{filter}} cargo test -p conflux-ui --test ui_e2e headless_gtk4_ui_ux_regression_suite

# Fast GTK4 UI verification (~10 s): lib unit tests + AT-SPI accessibility smoke
test-ui-fast:
    cargo test -p conflux-ui --lib
    cargo test -p conflux-ui --test atspi_smoke

# Full headless GTK4 UI E2E, AT-SPI smoke, and 21 UI snapshots
test-ui: test-ui-fast
    cargo test -p conflux-ui --test ui_e2e -- --test-threads=1
    cargo test -p conflux-ui --test ui_snapshots -- --test-threads=1

# Full CI-equivalent verification
test-all: check
    cargo test --workspace --lib -- --test-threads=2
    cargo test -p conflux-cli --test resilience_faults -- --test-threads=2
    cargo test -p conflux-ui --test atspi_smoke
    cargo test -p conflux-ui --test ui_e2e -- --test-threads=1
    cargo test -p conflux-ui --test ui_snapshots -- --test-threads=1

# Run live Docker verification for a protocol (bbb3|bbb4|jitsi|matrix|livekit) with auto-teardown
verify-live proto="bbb4":
    ./docker/verify-live.sh {{proto}}

# Run Tier 1 headless Docker DE/stack matrix (all|sway|kwin|x11-hicolor|minimal-nogpu-vp8)
test-matrix profile="all":
    ./docker/headless-matrix/run.sh {{profile}}

# Capture a one-shot per-thread delta CPU%, memory, FD, and redacted log snapshot of a running Conflux
profile-live secs="10":
    python3 scripts/profile_live.py {{secs}}

# Build optimized local binaries (`release-fast`, no ThinLTO) and atomically install to BINDIR
install:
    cargo build --profile release-fast -p conflux-ui -p conflux-cli
    mkdir -p "{{BINDIR}}"
    cp "{{CARGO_TARGET_DIR}}/release-fast/conflux" "{{BINDIR}}/conflux.new"
    mv -f "{{BINDIR}}/conflux.new" "{{BINDIR}}/conflux"
    cp "{{CARGO_TARGET_DIR}}/release-fast/conflux-cli" "{{BINDIR}}/conflux-cli.new"
    mv -f "{{BINDIR}}/conflux-cli.new" "{{BINDIR}}/conflux-cli"
    ls -lh "{{BINDIR}}/conflux" "{{BINDIR}}/conflux-cli"

# Fast UI-only optimized local install (`release-fast`)
install-ui:
    cargo build --profile release-fast -p conflux-ui
    mkdir -p "{{BINDIR}}"
    cp "{{CARGO_TARGET_DIR}}/release-fast/conflux" "{{BINDIR}}/conflux.new"
    mv -f "{{BINDIR}}/conflux.new" "{{BINDIR}}/conflux"
    ls -lh "{{BINDIR}}/conflux"

# Full ThinLTO release build & atomic install
install-release:
    cargo build --release -p conflux-ui -p conflux-cli
    mkdir -p "{{BINDIR}}"
    cp "{{CARGO_TARGET_DIR}}/release/conflux" "{{BINDIR}}/conflux.new"
    mv -f "{{BINDIR}}/conflux.new" "{{BINDIR}}/conflux"
    cp "{{CARGO_TARGET_DIR}}/release/conflux-cli" "{{BINDIR}}/conflux-cli.new"
    mv -f "{{BINDIR}}/conflux-cli.new" "{{BINDIR}}/conflux-cli"
    ls -lh "{{BINDIR}}/conflux" "{{BINDIR}}/conflux-cli"

# Install fast local Git pre-commit hook (privacy, size, boundaries, rustfmt)
install-hooks:
    ln -sf "../../scripts/git-pre-commit" .git/hooks/pre-commit
    echo "Installed .git/hooks/pre-commit -> scripts/git-pre-commit"

# Scan repository files for forbidden local-recorder symbols, accidental secrets, and optional external blocklist
privacy-scan:
    python3 scripts/privacy_scan.py
