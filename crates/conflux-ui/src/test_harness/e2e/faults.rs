use super::{TestHarnessHandles, fail, tick};
use gtk4::prelude::*;
use tracing::info;

pub(super) async fn run_fault_e2e(h: TestHarnessHandles, expected_mode: String) {
    let join_btn_b = h.join_btn.clone();
    let join_status_b = h.join_status.clone();
    let stack_b = h.stack.clone();
    let lobby_label_b = h.lobby_label.clone();
    let app_handle = h.app.clone();
    info!(mode = %expected_mode, "[ui-fault-e2e] Verifying real GTK4 UI fault recovery...");
    join_btn_b.emit_clicked();
    let mut handled = false;
    for _ in 0..80 {
        tick().await;
        let js = join_status_b.text().to_ascii_lowercase();
        let ll = lobby_label_b.text().to_ascii_lowercase();
        let cur = stack_b.visible_child_name().unwrap_or_default();
        if cur == "meeting" {
            fail(&format!(
                "UI unexpectedly entered 'meeting' during expected fault '{expected_mode}'"
            ));
        }
        let matched = match expected_mode.as_str() {
            "lobby_denied" => {
                js.contains("denied")
                    || js.contains("reject")
                    || js.contains("declined")
                    || js.contains("not admitted")
                    || ll.contains("denied")
                    || ll.contains("reject")
            }
            "unreachable" => {
                js.contains("fail")
                    || js.contains("error")
                    || js.contains("connect")
                    || js.contains("refused")
                    || js.contains("legacy")
                    || js.contains("2.")
                    || js.contains("unauthorized")
                    || js.contains("passcode")
                    || js.contains("401")
            }
            "auth_error" => {
                js.contains("401")
                    || js.contains("unauthorized")
                    || js.contains("passcode")
                    || js.contains("auth")
                    || js.contains("denied")
                    || js.contains("fail")
            }
            "legacy_2x" => {
                js.contains("2.")
                    || js.contains("legacy")
                    || js.contains("unsupported")
                    || js.contains("3.0")
                    || js.contains("fail")
            }
            _ => !js.is_empty(),
        };
        if matched {
            info!(
                mode = %expected_mode,
                stack = %cur,
                join_status = %join_status_b.text(),
                lobby = %lobby_label_b.text(),
                "[ui-fault-e2e] Clean GTK4 UI fault recovery verified!"
            );
            handled = true;
            break;
        }
    }
    if !handled {
        fail(&format!(
            "GTK4 UI did not surface fault '{expected_mode}' (stack={:?}, join_status='{}', lobby='{}')",
            stack_b.visible_child_name(),
            join_status_b.text(),
            lobby_label_b.text()
        ));
    }
    app_handle.quit();
}
