mod common;

use std::path::PathBuf;

const EXPECTED_SNAPSHOTS: &[&str] = &[
    "01_join_screen.png",
    "02_lobby_screen.png",
    "03_meeting_gallery.png",
    "04_meeting_speaker.png",
    "05_meeting_top_strip.png",
    "06_meeting_side_by_side.png",
    "07_meeting_focus.png",
    "08_meeting_people.png",
    "09_settings_audio_video.png",
    "10_settings_background.png",
    "11_bbb_whiteboard_breakouts.png",
    "12_bbb_live_polls.png",
    "13_presenter_companion.png",
    "14_save_room_dialog.png",
    "15_diagnostics_hud_e2ee.png",
    "16_settings_shortcuts.png",
    "17_settings_notifications.png",
    "18_settings_help.png",
    "19_presenter_second_monitor.png",
    "20_breakouts_templates_setup.png",
    "21_settings_video_codec.png",
];

#[test]
fn captures_gtk4_ui_snapshots_for_all_views_and_layouts() {
    let Some(headless) = common::HeadlessDisplay::start() else {
        eprintln!(
            "Skipping UI snapshot test: neither xvfb-run nor gnome-shell --headless is available"
        );
        return;
    };

    let out_dir = std::env::var_os("CONFLUX_UI_SNAPSHOT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/ui-snapshots")
        });

    let _ = std::fs::create_dir_all(&out_dir);
    for name in EXPECTED_SNAPSHOTS {
        let _ = std::fs::remove_file(out_dir.join(name));
    }

    let bin = env!("CARGO_BIN_EXE_conflux");
    let out_str = out_dir.to_string_lossy();
    let status = headless
        .command(bin, &["--snapshot-dir", &out_str])
        .status()
        .expect("failed to launch conflux for headless snapshot capture");

    assert!(
        status.success(),
        "conflux --snapshot-dir exited with {status}"
    );

    const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    for name in EXPECTED_SNAPSHOTS {
        let path = out_dir.join(name);
        assert!(
            path.exists(),
            "missing expected UI snapshot: {}",
            path.display()
        );
        let bytes = std::fs::read(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        assert!(
            bytes.len() > 5_000,
            "snapshot {} unexpectedly small ({} bytes)",
            path.display(),
            bytes.len()
        );
        assert_eq!(
            &bytes[..8],
            PNG_MAGIC,
            "snapshot {} is not a valid PNG",
            path.display()
        );
    }
}
