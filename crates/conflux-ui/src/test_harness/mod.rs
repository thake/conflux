//! Embedded headless GTK4 E2E and UX regression test harnesses.
//!
//! Extracted from `app.rs` so production UI code stays small and AI-readable,
//! and individual UX regression cases can be filtered via `CONFLUX_UX_FILTER` / `--ux-filter`.

mod e2e;
mod media_e2e;
mod self_test;
#[cfg(all(
    feature = "protocol-sfb",
    feature = "protocol-bbb",
    feature = "protocol-cms",
    feature = "protocol-jitsi",
    feature = "protocol-livekit",
    feature = "protocol-matrix"
))]
mod ux_regression;

use crate::state::{MediaState, UiMsg};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

pub(crate) use e2e::spawn_bbb_e2e_test;
pub(crate) use media_e2e::spawn_media_e2e_test;
pub(crate) use self_test::spawn_self_test;
#[cfg(all(
    feature = "protocol-sfb",
    feature = "protocol-bbb",
    feature = "protocol-cms",
    feature = "protocol-jitsi",
    feature = "protocol-livekit",
    feature = "protocol-matrix"
))]
pub(crate) use ux_regression::spawn_ux_regression_test;

#[cfg(not(all(
    feature = "protocol-sfb",
    feature = "protocol-bbb",
    feature = "protocol-cms",
    feature = "protocol-jitsi",
    feature = "protocol-livekit",
    feature = "protocol-matrix"
)))]
pub(crate) fn spawn_ux_regression_test(h: TestHarnessHandles) {
    tracing::error!("UX regression harness requires all 6 protocol-* features enabled");
    gtk4::prelude::ApplicationExt::quit(&h.app);
}

static UX_FILTER_OVERRIDE: OnceLock<Option<String>> = OnceLock::new();

/// Configures the `--ux-filter` substring without mutating process environment variables.
pub fn set_ux_filter(filter: Option<String>) {
    let cleaned = filter
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let _ = UX_FILTER_OVERRIDE.set(cleaned);
}

/// Returns `true` if the UX regression case `case_id` should run under the active
/// `CONFLUX_UX_FILTER` / `--ux-filter` setting (case-insensitive substring match).
#[cfg(all(
    feature = "protocol-sfb",
    feature = "protocol-bbb",
    feature = "protocol-cms",
    feature = "protocol-jitsi",
    feature = "protocol-livekit",
    feature = "protocol-matrix"
))]
pub(crate) struct StubControllerBackend {
    pub(crate) breakouts: Option<Arc<dyn conflux_core::BreakoutController>>,
    pub(crate) polls: Option<Arc<dyn conflux_core::PollController>>,
}

#[cfg(all(
    feature = "protocol-sfb",
    feature = "protocol-bbb",
    feature = "protocol-cms",
    feature = "protocol-jitsi",
    feature = "protocol-livekit",
    feature = "protocol-matrix"
))]
impl conflux_core::MeetingBackend for StubControllerBackend {
    fn protocol_id(&self) -> &'static str {
        "bbb"
    }
    fn display_name(&self) -> &'static str {
        "Stub Backend"
    }
    fn capabilities(&self) -> conflux_core::Capabilities {
        conflux_core::Capabilities::default()
    }
    fn subscribe(&self) -> tokio::sync::broadcast::Receiver<conflux_core::ConferenceEvent> {
        let (_tx, rx) = tokio::sync::broadcast::channel(1);
        rx
    }
    fn probe<'life0, 'life1, 'async_trait>(
        &'life0 self,
        _url: &'life1 str,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = conflux_core::CoreResult<conflux_core::BackendProbeReport>,
                > + Send
                + 'async_trait,
        >,
    >
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async { Err(conflux_core::CoreError::NotConnected) })
    }
    fn join<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 mut self,
        _url: &'life1 str,
        _name: &'life2 str,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = conflux_core::CoreResult<()>> + Send + 'async_trait>,
    >
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async { Ok(()) })
    }
    fn send_chat<'life0, 'life1, 'async_trait>(
        &'life0 self,
        _text: &'life1 str,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = conflux_core::CoreResult<()>> + Send + 'async_trait>,
    >
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async { Ok(()) })
    }
    fn send_typing<'life0, 'async_trait>(
        &'life0 self,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = conflux_core::CoreResult<()>> + Send + 'async_trait>,
    >
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async { Ok(()) })
    }
    fn leave<'life0, 'async_trait>(
        &'life0 mut self,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = conflux_core::CoreResult<()>> + Send + 'async_trait>,
    >
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async { Ok(()) })
    }
    fn breakouts(&self) -> Option<Arc<dyn conflux_core::BreakoutController>> {
        self.breakouts.clone()
    }
    fn polls(&self) -> Option<Arc<dyn conflux_core::PollController>> {
        self.polls.clone()
    }
}

#[allow(dead_code)]
pub(crate) fn ux_should_run(case_id: &str) -> bool {
    if let Some(override_filter) = UX_FILTER_OVERRIDE.get() {
        return match override_filter {
            None => true,
            Some(f) => case_id.to_ascii_lowercase().contains(f),
        };
    }
    static FILTER: OnceLock<Option<String>> = OnceLock::new();
    let filter = FILTER.get_or_init(|| {
        std::env::var("CONFLUX_UX_FILTER")
            .ok()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
    });
    match filter {
        None => true,
        Some(f) => case_id.to_ascii_lowercase().contains(f),
    }
}

#[allow(dead_code)]
#[derive(Clone)]
pub(crate) struct TestHarnessHandles {
    pub(crate) active_backend:
        Arc<tokio::sync::RwLock<Option<Box<dyn conflux_core::MeetingBackend>>>>,
    pub(crate) aec_check: gtk4::CheckButton,
    pub(crate) agc_check: gtk4::CheckButton,
    pub(crate) app: gtk4::Application,
    pub(crate) appearance_dropdown: gtk4::DropDown,
    pub(crate) apply_custom_bg: Rc<dyn Fn(std::path::PathBuf) -> Result<(), String>>,
    pub(crate) bg_custom_card: gtk4::Box,
    pub(crate) bg_custom_clear_btn: gtk4::Button,
    pub(crate) bg_custom_name_lbl: gtk4::Label,
    pub(crate) bg_custom_thumb: gtk4::Picture,
    pub(crate) bg_off_radio: gtk4::CheckButton,
    pub(crate) bg_rule_add_btn: gtk4::Button,
    pub(crate) bg_rule_browse_btn: gtk4::Button,
    pub(crate) bg_rule_effect_dropdown: gtk4::DropDown,
    pub(crate) bg_rule_pattern_entry: gtk4::Entry,
    pub(crate) bg_rule_pending_image: Rc<RefCell<Option<std::path::PathBuf>>>,
    pub(crate) bg_rule_scope_dropdown: gtk4::DropDown,
    pub(crate) bg_rules_list: gtk4::Box,
    pub(crate) bg_office_radio: gtk4::CheckButton,
    pub(crate) bg_soft_radio: gtk4::CheckButton,
    pub(crate) bg_strong_radio: gtk4::CheckButton,
    pub(crate) breakout_active_banner: gtk4::Box,
    pub(crate) breakout_active_controls_box: gtk4::Box,
    pub(crate) breakout_active_label: gtk4::Label,
    pub(crate) breakout_assign_list: gtk4::ListBox,
    pub(crate) breakout_assign_title: gtk4::Label,
    pub(crate) breakout_auto_assign_btn: gtk4::Button,
    pub(crate) breakout_clear_assign_btn: gtk4::Button,
    pub(crate) breakout_broadcast_btn: gtk4::Button,
    pub(crate) breakout_broadcast_entry: gtk4::Entry,
    pub(crate) breakout_broadcast_row: gtk4::Box,
    pub(crate) breakout_close_all_btn: gtk4::Button,
    pub(crate) breakout_create_btn: gtk4::Button,
    pub(crate) breakout_duration_row: gtk4::Box,
    pub(crate) breakout_duration_spin: gtk4::SpinButton,
    pub(crate) breakout_extend_btn: gtk4::Button,
    pub(crate) breakout_free_join_check: gtk4::CheckButton,
    pub(crate) breakout_leave_btn: gtk4::Button,
    pub(crate) breakout_names_box: gtk4::Box,
    pub(crate) breakout_names_expander: gtk4::Expander,
    pub(crate) breakout_names_list: gtk4::ListBox,
    pub(crate) breakout_room_count_spin: gtk4::SpinButton,
    pub(crate) breakout_setup_box: gtk4::Box,
    pub(crate) breakout_template_delete_btn: gtk4::Button,
    pub(crate) breakout_template_duplicate_btn: gtk4::Button,
    pub(crate) breakout_template_dropdown: gtk4::DropDown,
    pub(crate) breakout_template_name_entry: gtk4::Entry,
    pub(crate) breakout_template_save_btn: gtk4::Button,
    pub(crate) breakouts_dock_btn: gtk4::Button,
    pub(crate) breakouts_list: gtk4::ListBox,
    pub(crate) cam_btn: gtk4::Button,
    pub(crate) camera_dropdown: gtk4::DropDown,
    pub(crate) capturing_shortcut: Rc<RefCell<Option<crate::shortcuts::ShortcutAction>>>,
    pub(crate) chat_buffer: gtk4::TextBuffer,
    pub(crate) chat_list: gtk4::ListBox,
    pub(crate) chat_recipient_dropdown: gtk4::DropDown,
    pub(crate) chat_recipients: crate::ui_helpers::ChatRecipientList,
    pub(crate) chat_scroll: gtk4::ScrolledWindow,
    pub(crate) chat_send_btn: gtk4::Button,
    pub(crate) chat_view: gtk4::TextView,
    pub(crate) controls_wrap: gtk4::Box,
    pub(crate) devices_btn: gtk4::Button,
    pub(crate) diagnostics_hud: gtk4::Box,
    pub(crate) diagnostics_hud_check: gtk4::CheckButton,
    pub(crate) diagnostics_hud_close_btn: gtk4::Button,
    pub(crate) e2ee_active_hint: gtk4::Label,
    pub(crate) e2ee_badge: gtk4::Label,
    pub(crate) e2ee_entry: gtk4::PasswordEntry,
    pub(crate) editing_room_id: Rc<RefCell<Option<String>>>,
    pub(crate) enlarge_self_check: gtk4::CheckButton,
    pub(crate) first_shortcut_btn: Option<gtk4::Button>,
    pub(crate) focus_mode_btn: gtk4::CheckButton,
    pub(crate) fullscreen_check: gtk4::CheckButton,
    pub(crate) fullscreen_overlay_btn: gtk4::Button,
    pub(crate) gallery_mode_btn: gtk4::CheckButton,
    pub(crate) hide_self_check: gtk4::CheckButton,
    pub(crate) hide_whiteboard_check: gtk4::CheckButton,
    pub(crate) host_name_hint: gtk4::Label,
    pub(crate) hw_accel_check: gtk4::CheckButton,
    pub(crate) in_breakout_mode: Arc<std::sync::atomic::AtomicBool>,
    pub(crate) join_btn: gtk4::Button,
    pub(crate) join_in_flight: Rc<std::cell::Cell<bool>>,
    pub(crate) join_status: gtk4::Label,
    pub(crate) lang_dropdown: gtk4::DropDown,
    pub(crate) lang_restart_hint: gtk4::Label,
    pub(crate) layout_btn: gtk4::MenuButton,
    pub(crate) leave_btn: gtk4::Button,
    pub(crate) link_help_btn: gtk4::Button,
    pub(crate) lobby_label: gtk4::Label,
    pub(crate) local_preview_frame: gtk4::Overlay,
    pub(crate) local_preview_hand_badge: gtk4::Label,
    pub(crate) local_preview_reaction_badge: gtk4::Label,
    pub(crate) local_preview_picture: gtk4::Picture,
    pub(crate) max_videos_per_page_spin: gtk4::SpinButton,
    pub(crate) media: Rc<RefCell<MediaState>>,
    pub(crate) mic_btn: gtk4::Button,
    pub(crate) mic_dropdown: gtk4::DropDown,
    pub(crate) mic_level_bar: gtk4::ProgressBar,
    pub(crate) name_entry: gtk4::Entry,
    pub(crate) notif_chat_check: gtk4::CheckButton,
    pub(crate) notif_hand_check: gtk4::CheckButton,
    pub(crate) notif_unfocused_check: gtk4::CheckButton,
    pub(crate) ns_dropdown: gtk4::DropDown,
    pub(crate) parked_main_backend:
        Arc<tokio::sync::RwLock<Option<Box<dyn conflux_core::MeetingBackend>>>>,
    pub(crate) participants_list: gtk4::ListBox,
    pub(crate) passphrase_box: gtk4::Box,
    pub(crate) passphrase_label: gtk4::Label,
    pub(crate) people_dock_btn: gtk4::Button,
    pub(crate) poll_add_option_btn: gtk4::Button,
    pub(crate) poll_cancel_btn: gtk4::Button,
    pub(crate) poll_custom_options_list: gtk4::ListBox,
    pub(crate) poll_options_expander: gtk4::Expander,
    pub(crate) poll_controls_box: gtk4::Box,
    pub(crate) poll_options_box: gtk4::Box,
    pub(crate) poll_publish_btn: gtk4::Button,
    pub(crate) poll_question_entry: gtk4::Entry,
    pub(crate) poll_start_yn_btn: gtk4::Button,
    pub(crate) poll_status_label: gtk4::Label,
    pub(crate) polls_dock_btn: gtk4::Button,
    pub(crate) popout_screen_check: gtk4::CheckButton,
    pub(crate) prejoin_bg_browse_btn: gtk4::Button,
    pub(crate) prejoin_bg_dropdown: gtk4::DropDown,
    pub(crate) prejoin_cam_btn: gtk4::Button,
    pub(crate) prejoin_mic_bar: gtk4::ProgressBar,
    pub(crate) prejoin_mic_btn: gtk4::Button,
    pub(crate) prejoin_mic_test_btn: gtk4::Button,
    pub(crate) prejoin_picture: gtk4::Picture,
    pub(crate) prejoin_placeholder: gtk4::Box,
    pub(crate) pres_next_btn: gtk4::Button,
    pub(crate) pres_page_label: gtk4::Label,
    pub(crate) pres_prev_btn: gtk4::Button,
    pub(crate) pres_upload_btn: gtk4::Button,
    pub(crate) presenter_dock_btn: gtk4::Button,
    pub(crate) probe_btn: gtk4::Button,
    pub(crate) protocol_badge: gtk4::Label,
    pub(crate) raise_hand_btn: gtk4::Button,
    pub(crate) reaction_toast_label: gtk4::Label,
    pub(crate) reactions_btn: gtk4::MenuButton,
    pub(crate) rebuild_rooms: Rc<dyn Fn()>,
    pub(crate) rooms_list: gtk4::Box,
    pub(crate) rooms_search_entry: gtk4::SearchEntry,
    pub(crate) rt: Arc<tokio::runtime::Runtime>,
    pub(crate) save_room_btn: gtk4::Button,
    pub(crate) save_room_dialog_cancel_btn: gtk4::Button,
    pub(crate) save_room_dialog_name_entry: gtk4::Entry,
    pub(crate) save_room_dialog_save_btn: gtk4::Button,
    pub(crate) save_room_dialog_tags_entry: gtk4::Entry,
    pub(crate) save_room_dialog_url_entry: gtk4::Entry,
    pub(crate) save_room_dialog_window: gtk4::Window,
    pub(crate) session_gen: Arc<std::sync::atomic::AtomicU64>,
    pub(crate) settings_br_duration_spin: gtk4::SpinButton,
    pub(crate) settings_br_rooms_spin: gtk4::SpinButton,
    pub(crate) settings_stack: gtk4::Stack,
    pub(crate) settings_window: gtk4::Window,
    pub(crate) share_btn: gtk4::Button,
    pub(crate) share_screen_audio_check: gtk4::CheckButton,
    pub(crate) shortcuts_reset_btn: gtk4::Button,
    pub(crate) show_sidebar_check: gtk4::CheckButton,
    pub(crate) side_by_side_btn: gtk4::CheckButton,
    pub(crate) sidebar: gtk4::Box,
    pub(crate) sidebar_close_btn: gtk4::Button,
    pub(crate) sidebar_dock_btn: gtk4::Button,
    pub(crate) sidebar_stack: gtk4::Stack,
    pub(crate) simulcast_check: gtk4::CheckButton,
    pub(crate) speaker_btn: gtk4::Button,
    pub(crate) speaker_dropdown: gtk4::DropDown,
    pub(crate) speaker_mode_btn: gtk4::CheckButton,
    pub(crate) stack: gtk4::Stack,
    pub(crate) stage_container: gtk4::Box,
    pub(crate) stats_keys_lbl: gtk4::Label,
    pub(crate) stats_popover: gtk4::Popover,
    pub(crate) stats_screen_lbl: gtk4::Label,
    pub(crate) stats_video_lbl: gtk4::Label,
    pub(crate) status_badge: gtk4::Label,
    pub(crate) status_pill: gtk4::Box,
    pub(crate) strip_left_btn: gtk4::CheckButton,
    pub(crate) test_mic_btn: gtk4::Button,
    pub(crate) test_video_btn: gtk4::Button,
    pub(crate) test_video_preview: gtk4::Picture,
    pub(crate) top_strip_btn: gtk4::CheckButton,
    pub(crate) typing_label: gtk4::Label,
    pub(crate) ui_tx: async_channel::Sender<UiMsg>,
    pub(crate) upload_presentation: Rc<dyn Fn(std::path::PathBuf)>,
    pub(crate) url_entry: gtk4::Entry,
    pub(crate) video_codec_dropdown: gtk4::DropDown,
    pub(crate) video_picture: gtk4::Picture,
    pub(crate) wb_draw_toggle_btn: gtk4::ToggleButton,
    pub(crate) screencast_gen: Arc<std::sync::atomic::AtomicU64>,
    pub(crate) webrtc_start_gen: Arc<std::sync::atomic::AtomicU64>,
    pub(crate) whiteboard_draw_bar: gtk4::Box,
    pub(crate) window: gtk4::ApplicationWindow,
}
