# Canonical Conflux developer & AI-agent workflows (`make <target>`).
# Mirrors `justfile` for environments without `just`.

CARGO_BUILD_JOBS ?= 2
export CARGO_BUILD_JOBS
FILTER ?=

.PHONY: help check fmt test-fast test-core test-ux test-ui test-all install privacy-scan

help:
	@echo "Targets: check, fmt, test-fast, test-core, test-ux [FILTER=R22.3], test-ui, test-all, install, privacy-scan"

check:
	cargo fmt --all -- --check
	cargo clippy --workspace --all-targets -- -D warnings
	cargo check -p conflux-core --all-targets --no-default-features --features protocol-sfb
	cargo check -p conflux-core --all-targets --no-default-features --features protocol-bbb
	cargo check -p conflux-core --all-targets --no-default-features --features protocol-livekit
	cargo check -p conflux-core --all-targets --no-default-features --features protocol-cms

fmt:
	cargo fmt --all

test-fast:
	cargo test -p conflux-ui --lib
	cargo test --lib -- --test-threads=2

test-core:
	cargo test -p conflux-core --lib -- --test-threads=4
	cargo test -p conflux-core --test resilience_faults -- --test-threads=2

test-ux:
	CONFLUX_UX_FILTER="$(FILTER)" cargo test -p conflux-ui --test ui_e2e headless_gtk4_ui_ux_regression_suite

test-ui:
	cargo test -p conflux-ui --lib
	cargo test -p conflux-ui --test atspi_smoke
	cargo test -p conflux-ui --test ui_e2e -- --test-threads=1
	cargo test -p conflux-ui --test ui_snapshots -- --test-threads=1

test-all: check
	cargo test --workspace --lib -- --test-threads=2
	cargo test -p conflux-core --test resilience_faults -- --test-threads=2
	cargo test -p conflux-ui --test atspi_smoke
	cargo test -p conflux-ui --test ui_e2e -- --test-threads=1
	cargo test -p conflux-ui --test ui_snapshots -- --test-threads=1

install:
	cargo build --release -p conflux-ui
	mkdir -p ~/.local/bin
	cp target/release/conflux ~/.local/bin/conflux.new
	mv -f ~/.local/bin/conflux.new ~/.local/bin/conflux
	ls -lh ~/.local/bin/conflux

privacy-scan:
	@if git diff | grep -iE "justice\.nsw\.gov|video\.nrw\.de|989890001|Tla\.N04VLX3odSANhwXrSA|dc2plvcse|dc1plvcse|45pjXWHLm|150\.5\.28|93\.184\.139|local.?record|record_meeting|start_recording"; then \
		echo "ERROR: Forbidden pattern found in git diff!"; exit 1; \
	else \
		echo "PRIVACY_AND_RECORDER_SCAN_CLEAN"; \
	fi
