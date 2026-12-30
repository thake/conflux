//! Native Linux GTK4 desktop client for Conflux (`lib.rs` + thin `main.rs` entry point).
//!
//! # UI & Session Invariants
//! - **Generation-gated session isolation:**
//!   - `session_gen` (`AtomicU64`) increments on every Join, Leave, and server-initiated exit;
//!     all backend-produced events arrive via `UiMsg::SessionScoped { session_gen, msg }` and are
//!     discarded immediately when stale.
//!   - `webrtc_start_gen` (`AtomicU64`) cancels stale in-flight `start_webrtc_media()` tasks
//!     across Lobby and Breakout transitions.
//!   - `breakout_gen` (`AtomicU64`) prevents abandoned breakout joins from overwriting
//!     `active_backend` or dropping `parked_main_backend`.
//! - **Lobby privacy invariant:** Never start live mic, camera, SRTP, or ScreenCast while
//!   `stack != "meeting"`. Returning to Lobby from an active call must tear down live media,
//!   release screen-sleep inhibition, clear coupled widgets, and re-arm `webrtc_media_pending`.
//! - **Capability-driven UI:** Dock controls and toolbars strictly reflect [`conflux_core::Capabilities`];
//!   revoking `caps.screenshare` mid-share must immediately stop local capture and Presenter Companion.
//! - **100% 8-locale i18n parity:** Every `tr*()` key and placeholder must match across all 8 JSON
//!   files in `locales/` (verified by `i18n::tests`).
//! - **Headless testing only:** Automated GTK4 tests (`ui_e2e`, `ui_snapshots`, `atspi_smoke`)
//!   always run headless under Xvfb without launching visible desktop windows.

pub mod app;
pub(crate) mod chat;
pub(crate) mod config;
pub(crate) mod desktop_env;
pub(crate) mod help_page;
pub(crate) mod i18n;
pub(crate) mod icons;
pub(crate) mod meeting_view;
#[cfg(any(debug_assertions, feature = "test-harness"))]
pub mod memory_safety_tests;
pub(crate) mod prejoin_view;
pub(crate) mod presentation;
pub(crate) mod presenter_strip;
pub(crate) mod presenter_window;
pub mod registry;
pub use registry::default_registry;
pub mod session_machine;
pub(crate) mod settings_dialog;
pub(crate) mod shortcuts;
#[cfg(any(debug_assertions, feature = "test-harness"))]
pub(crate) mod snapshot_demo;
#[cfg(any(debug_assertions, feature = "test-harness"))]
pub(crate) mod snapshots;
pub(crate) mod stage;
pub(crate) mod state;
#[cfg(any(debug_assertions, feature = "test-harness"))]
pub(crate) mod test_harness;
pub(crate) mod theme;
pub(crate) mod ui_helpers;
pub(crate) mod video_paintable;

/// Returns the persisted `hardware_acceleration` user setting so `main.rs` can configure
/// `GSK_RENDERER=cairo` before GTK4 initializes when hardware acceleration is disabled.
pub fn saved_hardware_acceleration_enabled() -> bool {
    config::UserSettings::load().hardware_acceleration
}

/// Sets the `--ux-filter` substring without mutating process environment variables.
#[cfg(any(debug_assertions, feature = "test-harness"))]
pub fn set_ux_filter(filter: Option<String>) {
    test_harness::set_ux_filter(filter);
}
