# Canonical Conflux developer & AI-agent workflows (`just <recipe>`).
# Equivalent targets are also provided in `Makefile`.

set export
CARGO_BUILD_JOBS := env_var_or_default("CARGO_BUILD_JOBS", "2")

default:
    @just --list

# Formatting, strict workspace Clippy, and protocol feature-flag isolation checks
check:
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo check -p conflux-core --all-targets --no-default-features --features protocol-sfb
    cargo check -p conflux-core --all-targets --no-default-features --features protocol-bbb
    cargo check -p conflux-core --all-targets --no-default-features --features protocol-livekit
    cargo check -p conflux-core --all-targets --no-default-features --features protocol-cms

# Auto-format all crates
fmt:
    cargo fmt --all

# Fast unit tests (UI lib + pure protocol crates, no GTK/Xvfb launch)
test-fast:
    cargo test -p conflux-ui --lib
    cargo test --lib -- --test-threads=2

# Core backend + resilience fault tests
test-core:
    cargo test -p conflux-core --lib -- --test-threads=4
    cargo test -p conflux-core --test resilience_faults -- --test-threads=2

# Targeted or full headless GTK4 UX regression suite (e.g. `just test-ux R22.3`)
test-ux filter="":
    CONFLUX_UX_FILTER={{filter}} cargo test -p conflux-ui --test ui_e2e headless_gtk4_ui_ux_regression_suite

# Full headless GTK4 UI E2E, AT-SPI smoke, and 19 UI snapshots
test-ui:
    cargo test -p conflux-ui --lib
    cargo test -p conflux-ui --test atspi_smoke
    cargo test -p conflux-ui --test ui_e2e -- --test-threads=1
    cargo test -p conflux-ui --test ui_snapshots -- --test-threads=1

# Full CI-equivalent verification
test-all: check
    cargo test --workspace --lib -- --test-threads=2
    cargo test -p conflux-core --test resilience_faults -- --test-threads=2
    cargo test -p conflux-ui --test atspi_smoke
    cargo test -p conflux-ui --test ui_e2e -- --test-threads=1
    cargo test -p conflux-ui --test ui_snapshots -- --test-threads=1

# Build release binary and atomically install to ~/.local/bin/conflux
install:
    cargo build --release -p conflux-ui
    mkdir -p ~/.local/bin
    cp target/release/conflux ~/.local/bin/conflux.new
    mv -f ~/.local/bin/conflux.new ~/.local/bin/conflux
    ls -lh ~/.local/bin/conflux

# Verify git diff has zero forbidden CMS domains/secrets and zero local recorders
privacy-scan:
    @if git diff | grep -iE "justice\.nsw\.gov|video\.nrw\.de|989890001|Tla\.N04VLX3odSANhwXrSA|dc2plvcse|dc1plvcse|45pjXWHLm|150\.5\.28|93\.184\.139|local.?record|record_meeting|start_recording"; then \
        echo "ERROR: Forbidden pattern found in git diff!"; exit 1; \
    else \
        echo "PRIVACY_AND_RECORDER_SCAN_CLEAN"; \
    fi
