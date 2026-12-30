use super::TestHarnessHandles;
use crate::config::UserSettings;
use crate::i18n::tr;
use crate::prejoin_view::PreJoinView;
use crate::registry::default_registry;
use crate::stage::rebuild_stage;
use crate::state::{LayoutMode, UiMsg};
use crate::theme::{DockStyle, set_dock_btn_state};
use crate::ui_helpers::DEPARTED_RECIPIENT_SENTINEL;
use conflux_core::{ConferenceEvent, ConferenceState};
use conflux_media::BackgroundEffect;
use gtk4::prelude::*;
use gtk4::{gdk, glib};
use std::rc::Rc;
use std::sync::Arc;
use tracing::{error, info};

mod pointer_drag;
mod rounds_10_16;
mod rounds_17_20;
mod rounds_1_2;
mod rounds_21_22;
mod rounds_24_28;
mod rounds_26_28;
mod rounds_29;
mod rounds_30;
mod rounds_31;
mod rounds_31_live;
mod rounds_32;
mod rounds_33;
mod rounds_34;
mod rounds_35;
mod rounds_3_5;
mod rounds_6_9;

pub(crate) fn spawn_ux_regression_test(h: TestHarnessHandles) {
    let app_u = h.app.clone();
    glib::spawn_future_local(async move {
        let mut failures: Vec<String> = Vec::new();
        let mut ran_cases: usize = 0;
        rounds_1_2::run_rounds_1_2(&h, &mut failures, &mut ran_cases).await;
        rounds_3_5::run_rounds_3_5(&h, &mut failures, &mut ran_cases).await;
        rounds_6_9::run_rounds_6_9(&h, &mut failures, &mut ran_cases).await;
        rounds_10_16::run_rounds_10_16(&h, &mut failures, &mut ran_cases).await;
        rounds_17_20::run_rounds_17_20(&h, &mut failures, &mut ran_cases).await;
        rounds_21_22::run_rounds_21_22(&h, &mut failures, &mut ran_cases).await;
        rounds_24_28::run_rounds_24_28(&h, &mut failures, &mut ran_cases).await;
        rounds_26_28::run_rounds_26_28(&h, &mut failures, &mut ran_cases).await;
        rounds_29::run_rounds_29(&h, &mut failures, &mut ran_cases).await;
        rounds_30::run_rounds_30(&h, &mut failures, &mut ran_cases).await;
        rounds_31::run_rounds_31(&h, &mut failures, &mut ran_cases).await;
        rounds_31_live::run_rounds_31_live(&h, &mut failures, &mut ran_cases).await;
        rounds_32::run_rounds_32(&h, &mut failures, &mut ran_cases).await;
        rounds_33::run_rounds_33(&h, &mut failures, &mut ran_cases).await;
        rounds_34::run_rounds_34(&h, &mut failures, &mut ran_cases).await;
        rounds_35::run_rounds_35(&h, &mut failures, &mut ran_cases).await;
        if failures.is_empty() {
            info!(
                ran_cases,
                "[ux-regression] ALL filtered UX assertions PASSED!"
            );
            app_u.quit();
        } else {
            for f in &failures {
                error!("[ux-regression] FAILED: {f}");
            }
            std::process::exit(1);
        }
    });
}
