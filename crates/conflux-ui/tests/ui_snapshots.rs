use std::path::PathBuf;
use std::process::Command;

const EXPECTED_SNAPSHOTS: &[&str] = &[
    "01_join_screen.png",
    "02_lobby_screen.png",
    "03_meeting_gallery.png",
    "04_meeting_speaker.png",
    "05_meeting_top_strip.png",
    "06_meeting_side_by_side.png",
    "07_meeting_focus.png",
    "08_meeting_people.png",
];

#[test]
fn captures_gtk4_ui_snapshots_for_all_views_and_layouts() {
    // Skip gracefully only if no display server (Wayland/X11) is available in headless CI.
    if std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_none() {
        eprintln!("Skipping UI snapshot test: neither WAYLAND_DISPLAY nor DISPLAY is set");
        return;
    }

    let out_dir = std::env::var_os("CONFLUX_UI_SNAPSHOT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/ui-snapshots")
        });

    let _ = std::fs::create_dir_all(&out_dir);
    for name in EXPECTED_SNAPSHOTS {
        let _ = std::fs::remove_file(out_dir.join(name));
    }

    let bin = env!("CARGO_BIN_EXE_conflux");
    let status = Command::new(bin)
        .arg("--snapshot-dir")
        .arg(&out_dir)
        .status()
        .expect("failed to launch conflux for snapshot capture");

    assert!(
        status.success(),
        "conflux --snapshot-dir exited with {status}"
    );

    const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    for name in EXPECTED_SNAPSHOTS {
        let path = out_dir.join(name);
        assert!(path.exists(), "missing expected UI snapshot: {}", path.display());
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
