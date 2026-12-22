//! Modular headless GTK4 E2E drivers per protocol + protocol-neutral live interop peer.
//!
//! Dispatched by `conflux --bbb-e2e-test <url>` (kept under the existing CLI flag for backward
//! compatibility) according to the active test mode environment variables:
//! - `CONFLUX_UI_EXPECT_FAIL=<mode>` → [`faults`]
//! - `CONFLUX_MATRIX_UI_E2E=1` → [`matrix`]
//! - `CONFLUX_JITSI_UI_E2E=1` → [`jitsi`]
//! - `CONFLUX_LIVEKIT_UI_E2E=1` → [`livekit`]
//! - `CONFLUX_CMS_UI_E2E=1` → [`cms`]
//! - `CONFLUX_INTEROP_DIR=<dir>` (or legacy `CONFLUX_BBB_UI_INTEROP_DIR=<dir>`) → [`interop_peer`]
//! - default → [`bbb`] (BigBlueButton 3.0 / 4.0 full UI E2E)

mod bbb;
mod cms;
mod faults;
mod interop_peer;
mod jitsi;
mod livekit;
mod matrix;

use super::TestHarnessHandles;
use gtk4::glib;
use tracing::error;

pub(super) fn fail(msg: &str) -> ! {
    error!("[ui-e2e] FAILED: {msg}");
    std::process::exit(1);
}

pub(super) fn tick() -> impl std::future::Future<Output = ()> {
    glib::timeout_future(std::time::Duration::from_millis(120))
}

pub(crate) fn spawn_bbb_e2e_test(h: TestHarnessHandles) {
    glib::spawn_future_local(async move {
        if let Ok(expected_mode) = std::env::var("CONFLUX_UI_EXPECT_FAIL") {
            faults::run_fault_e2e(h, expected_mode).await;
            return;
        }
        if std::env::var("CONFLUX_MATRIX_UI_E2E").is_ok() {
            matrix::run_matrix_e2e(h).await;
            return;
        }
        if std::env::var("CONFLUX_JITSI_UI_E2E").is_ok() {
            jitsi::run_jitsi_e2e(h).await;
            return;
        }
        if std::env::var("CONFLUX_LIVEKIT_UI_E2E").is_ok() {
            livekit::run_livekit_e2e(h).await;
            return;
        }
        if std::env::var("CONFLUX_CMS_UI_E2E").is_ok() {
            cms::run_cms_e2e(h).await;
            return;
        }
        if let Ok(interop_dir) = std::env::var("CONFLUX_INTEROP_DIR")
            .or_else(|_| std::env::var("CONFLUX_BBB_UI_INTEROP_DIR"))
        {
            interop_peer::run_interop_peer(h, interop_dir).await;
            return;
        }

        let viewer_only = std::env::var("CONFLUX_BBB_VIEWER_ONLY").is_ok();
        let test_lk_media = std::env::var("CONFLUX_BBB_TEST_LIVEKIT_MEDIA").is_ok();
        bbb::run_bbb_e2e(h, viewer_only, test_lk_media).await;
    });
}
