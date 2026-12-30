# Canonical Conflux developer & AI-agent workflows (`make <target>`).
# Mirrors `justfile` for environments without `just`.

CARGO_BUILD_JOBS ?= 2
export CARGO_BUILD_JOBS
CARGO_TARGET_DIR ?= target
export CARGO_TARGET_DIR
BINDIR ?= $(HOME)/.local/bin
FILTER ?=
PROTO ?= bbb4
PROFILE_SECS ?= 10
MATRIX_PROFILE ?= all

.PHONY: help check check-fast size-check boundary-check fmt test-fast test-parity test-core test-ux test-ui test-ui-fast test-all test-matrix fuzz-smoke verify-live profile-live install install-ui install-release install-hooks privacy-scan

help:
	@echo "Targets: check, check-fast, size-check, boundary-check, fmt, test-fast, test-parity, test-core, test-ux [FILTER=R22.3], test-ui, test-ui-fast, test-all, test-matrix [MATRIX_PROFILE=all|sway|kwin|x11-hicolor|minimal-nogpu-vp8], fuzz-smoke, verify-live [PROTO=bbb3|bbb4|jitsi|matrix|livekit], profile-live [PROFILE_SECS=10], install, install-ui, install-release, install-hooks, privacy-scan"

size-check:
	python3 scripts/check_file_sizes.py

boundary-check:
	python3 scripts/check_boundaries.py

check-fast: size-check boundary-check privacy-scan
	cargo fmt --all -- --check
	cargo clippy --workspace --all-targets -- -D warnings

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

fmt:
	cargo fmt --all

test-fast:
	cargo test -p conflux-ui --lib
	cargo test --lib -- --test-threads=2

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

test-core:
	cargo test -p conflux-core -p conflux-sfb -p conflux-bbb -p conflux-livekit -p conflux-cms -p conflux-jitsi -p conflux-matrix --lib -- --test-threads=4
	cargo test -p conflux-cli --test resilience_faults -- --test-threads=2

test-ux:
	CONFLUX_UX_FILTER="$(FILTER)" cargo test -p conflux-ui --test ui_e2e headless_gtk4_ui_ux_regression_suite

test-ui-fast:
	cargo test -p conflux-ui --lib
	cargo test -p conflux-ui --test atspi_smoke

test-ui: test-ui-fast
	cargo test -p conflux-ui --test ui_e2e -- --test-threads=1
	cargo test -p conflux-ui --test ui_snapshots -- --test-threads=1

test-all: check
	cargo test --workspace --lib -- --test-threads=2
	cargo test -p conflux-cli --test resilience_faults -- --test-threads=2
	cargo test -p conflux-ui --test atspi_smoke
	cargo test -p conflux-ui --test ui_e2e -- --test-threads=1
	cargo test -p conflux-ui --test ui_snapshots -- --test-threads=1

verify-live:
	./docker/verify-live.sh "$(PROTO)"

test-matrix:
	./docker/headless-matrix/run.sh "$(MATRIX_PROFILE)"

profile-live:
	python3 scripts/profile_live.py "$(PROFILE_SECS)"

install:
	cargo build --profile release-fast -p conflux-ui -p conflux-cli
	mkdir -p "$(BINDIR)"
	cp "$(CARGO_TARGET_DIR)/release-fast/conflux" "$(BINDIR)/conflux.new"
	mv -f "$(BINDIR)/conflux.new" "$(BINDIR)/conflux"
	cp "$(CARGO_TARGET_DIR)/release-fast/conflux-cli" "$(BINDIR)/conflux-cli.new"
	mv -f "$(BINDIR)/conflux-cli.new" "$(BINDIR)/conflux-cli"
	ls -lh "$(BINDIR)/conflux" "$(BINDIR)/conflux-cli"

install-ui:
	cargo build --profile release-fast -p conflux-ui
	mkdir -p "$(BINDIR)"
	cp "$(CARGO_TARGET_DIR)/release-fast/conflux" "$(BINDIR)/conflux.new"
	mv -f "$(BINDIR)/conflux.new" "$(BINDIR)/conflux"
	ls -lh "$(BINDIR)/conflux"

install-release:
	cargo build --release -p conflux-ui -p conflux-cli
	mkdir -p "$(BINDIR)"
	cp "$(CARGO_TARGET_DIR)/release/conflux" "$(BINDIR)/conflux.new"
	mv -f "$(BINDIR)/conflux.new" "$(BINDIR)/conflux"
	cp "$(CARGO_TARGET_DIR)/release/conflux-cli" "$(BINDIR)/conflux-cli.new"
	mv -f "$(BINDIR)/conflux-cli.new" "$(BINDIR)/conflux-cli"
	ls -lh "$(BINDIR)/conflux" "$(BINDIR)/conflux-cli"

install-hooks:
	ln -sf "../../scripts/git-pre-commit" .git/hooks/pre-commit
	@echo "Installed .git/hooks/pre-commit -> scripts/git-pre-commit"

privacy-scan:
	python3 scripts/privacy_scan.py

fuzz-smoke:
	cargo test -p conflux-cli --test parser_fuzz_smoke -- --nocapture
