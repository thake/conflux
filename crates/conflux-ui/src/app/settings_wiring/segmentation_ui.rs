//! Settings -> Background UI for:
//! - Animated built-in background presets (`Ambient Aurora`, `Soft Daylight Motion`)
//! - Custom looping video background selector (`.mp4` / `.webm` / `.mov` / `.mkv`)
//! - 3-tier AI segmentation engine selector (`Fast 256×144`, `Balanced 320×192`,
//!   and optional user-downloaded `Ultra — RVM Matting` with explicit GPL-3.0 notice,
//!   SHA-256 checksum verification, progress indicator, and Delete button)
//! - Active Vulkan GPU vs CPU compute status indicator.

use crate::app::context::AppContext;
use crate::i18n::{tr, tr_fmt};
use conflux_media::{
    BackgroundEffect, BackgroundPreset, SegmentationQuality, active_effects_gpu_adapter_name,
    delete_rvm_model, download_rvm_model, is_rvm_model_installed, set_global_segmentation_quality,
};
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Box as GtkBox, Button, CheckButton, DropDown, Label, Orientation, Separator, StringList,
};
use std::rc::Rc;

pub(crate) struct BgAdvancedWidgets {
    pub(crate) animated_box: GtkBox,
    pub(crate) bg_aurora_radio: CheckButton,
    pub(crate) bg_studio_motion_radio: CheckButton,
    pub(crate) bg_video_radio: CheckButton,
    pub(crate) bg_video_browse_btn: Button,
    pub(crate) seg_box: GtkBox,
    pub(crate) seg_quality_dropdown: DropDown,
    pub(crate) seg_gpu_status_lbl: Label,
    pub(crate) rvm_card: GtkBox,
    pub(crate) rvm_status_lbl: Label,
    pub(crate) rvm_action_btn: Button,
}

fn quality_to_idx(q: SegmentationQuality) -> u32 {
    match q {
        SegmentationQuality::Fast => 0,
        SegmentationQuality::Balanced => 1,
        SegmentationQuality::UltraRvm => 2,
    }
}

fn idx_to_quality(idx: u32) -> SegmentationQuality {
    match idx {
        0 => SegmentationQuality::Fast,
        2 => SegmentationQuality::UltraRvm,
        _ => SegmentationQuality::Balanced,
    }
}

pub(crate) fn build_bg_advanced_widgets(
    group_radio: &CheckButton,
    initial_bg: &BackgroundEffect,
    initial_quality_key: &str,
) -> BgAdvancedWidgets {
    // --- Animated & Custom Video Presets ---
    let animated_box = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(6)
        .build();
    let bg_aurora_radio = CheckButton::builder()
        .label(tr("settings.bg_aurora"))
        .group(group_radio)
        .build();
    let bg_studio_motion_radio = CheckButton::builder()
        .label(tr("settings.bg_studio_motion"))
        .group(group_radio)
        .build();
    let video_row = GtkBox::new(Orientation::Horizontal, 10);
    let bg_video_radio = CheckButton::builder()
        .label(tr("settings.bg_custom_video"))
        .group(group_radio)
        .hexpand(true)
        .build();
    let bg_video_browse_btn = Button::builder()
        .label(tr("settings.bg_choose_video"))
        .tooltip_text(tr("settings.bg_video_tooltip"))
        .build();
    video_row.append(&bg_video_radio);
    video_row.append(&bg_video_browse_btn);

    match initial_bg {
        BackgroundEffect::Preset(BackgroundPreset::AnimatedAurora) => {
            bg_aurora_radio.set_active(true);
        }
        BackgroundEffect::Preset(BackgroundPreset::AnimatedStudio) => {
            bg_studio_motion_radio.set_active(true);
        }
        BackgroundEffect::Video(_) => {
            bg_video_radio.set_active(true);
        }
        _ => {}
    }

    animated_box.append(&bg_aurora_radio);
    animated_box.append(&bg_studio_motion_radio);
    animated_box.append(&video_row);

    // --- Segmentation Engine & Vulkan GPU Status ---
    let seg_box = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .build();
    seg_box.append(&Separator::new(Orientation::Horizontal));
    seg_box.append(
        &Label::builder()
            .label(tr("settings.seg_heading"))
            .css_classes(["heading"])
            .xalign(0.0)
            .margin_top(4)
            .build(),
    );
    let tier_labels = [
        tr("settings.seg_fast"),
        tr("settings.seg_balanced"),
        tr("settings.seg_ultra_rvm"),
    ];
    let tier_refs: Vec<&str> = tier_labels.iter().map(String::as_str).collect();
    let seg_quality_dropdown =
        DropDown::new(Some(StringList::new(&tier_refs)), gtk4::Expression::NONE);
    let init_q = SegmentationQuality::from_key(initial_quality_key);
    seg_quality_dropdown.set_selected(quality_to_idx(init_q));

    let seg_gpu_status_lbl = Label::builder()
        .label(format_gpu_status_label_nonblocking())
        .css_classes(["dim-label", "chat-time"])
        .wrap(true)
        .xalign(0.0)
        .build();

    let rvm_installed = is_rvm_model_installed();
    let rvm_card = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(6)
        .visible(init_q == SegmentationQuality::UltraRvm || rvm_installed)
        .css_classes(["help-protocol-card"])
        .build();
    let rvm_notice = Label::builder()
        .label(tr("settings.rvm_gpl_notice"))
        .css_classes(["dim-label", "chat-time"])
        .wrap(true)
        .xalign(0.0)
        .build();
    let rvm_row = GtkBox::new(Orientation::Horizontal, 8);
    let rvm_status_lbl = Label::builder()
        .label(if rvm_installed {
            tr("settings.rvm_installed")
        } else {
            tr("settings.rvm_not_installed")
        })
        .xalign(0.0)
        .hexpand(true)
        .wrap(true)
        .css_classes(["dim-label", "chat-time"])
        .build();
    let rvm_action_btn = Button::builder()
        .label(if rvm_installed {
            tr("settings.rvm_delete")
        } else {
            tr("settings.rvm_download")
        })
        .valign(gtk4::Align::Center)
        .build();
    if !rvm_installed {
        rvm_action_btn.add_css_class("suggested-action");
    }
    rvm_row.append(&rvm_status_lbl);
    rvm_row.append(&rvm_action_btn);
    rvm_card.append(&rvm_notice);
    rvm_card.append(&rvm_row);

    seg_box.append(&seg_quality_dropdown);
    seg_box.append(&seg_gpu_status_lbl);
    seg_box.append(&rvm_card);

    BgAdvancedWidgets {
        animated_box,
        bg_aurora_radio,
        bg_studio_motion_radio,
        bg_video_radio,
        bg_video_browse_btn,
        seg_box,
        seg_quality_dropdown,
        seg_gpu_status_lbl,
        rvm_card,
        rvm_status_lbl,
        rvm_action_btn,
    }
}

pub(crate) fn format_gpu_status_label_from_adapter(adapter: Option<&str>) -> String {
    if !conflux_media::is_hw_accel_enabled() {
        return tr("settings.seg_backend_cpu_disabled");
    }
    match adapter {
        Some(name) => tr_fmt("settings.seg_backend_vulkan", &[("gpu", name)]),
        None => tr("settings.seg_backend_cpu_fallback"),
    }
}

pub(crate) fn format_gpu_status_label_nonblocking() -> String {
    if !conflux_media::is_hw_accel_enabled() {
        return tr("settings.seg_backend_cpu_disabled");
    }
    match conflux_media::try_cached_effects_gpu_adapter_name() {
        Some(adapter) => format_gpu_status_label_from_adapter(adapter.as_deref()),
        None => tr_fmt(
            "settings.seg_backend_vulkan",
            &[("gpu", "Auto (on demand)")],
        ),
    }
}

pub(crate) fn spawn_gpu_probe_refresh(
    ui_tx: async_channel::Sender<crate::state::UiMsg>,
    probe_effects_gpu: bool,
) {
    std::thread::Builder::new()
        .name("conflux-gpu-probe".into())
        .spawn(move || {
            let video_summary = conflux_media::active_summary_label();
            let effects_gpu = if !conflux_media::is_hw_accel_enabled() {
                None
            } else if probe_effects_gpu {
                active_effects_gpu_adapter_name()
            } else {
                conflux_media::try_cached_effects_gpu_adapter_name().flatten()
            };
            let _ = ui_tx.send_blocking(crate::state::UiMsg::GpuCapabilitiesReady {
                video_summary,
                effects_gpu,
            });
        })
        .ok();
}

pub(crate) fn wire_segmentation_settings(ctx: &Rc<AppContext>) {
    // 1. Segmentation quality dropdown
    {
        let ctx_c = Rc::clone(ctx);
        ctx.settings
            .bg_adv
            .seg_quality_dropdown
            .connect_selected_notify(move |dd| {
                let q = idx_to_quality(dd.selected());
                let installed = is_rvm_model_installed();
                ctx_c
                    .settings
                    .bg_adv
                    .rvm_card
                    .set_visible(q == SegmentationQuality::UltraRvm || installed);
                ctx_c
                    .settings
                    .bg_adv
                    .seg_gpu_status_lbl
                    .set_text(&format_gpu_status_label_nonblocking());
                if conflux_media::is_hw_accel_enabled()
                    && conflux_media::try_cached_effects_gpu_adapter_name().is_none()
                {
                    spawn_gpu_probe_refresh(ctx_c.ui_tx.clone(), true);
                }
                set_global_segmentation_quality(q);
                let mut m = ctx_c.media.borrow_mut();
                m.settings.segmentation_quality = q.as_key().to_string();
                if m.persist_settings {
                    m.settings.save();
                }
            });
    }

    // 2. Refresh GPU status label whenever HW Acceleration checkbox is toggled (non-blocking)
    {
        let lbl = ctx.settings.bg_adv.seg_gpu_status_lbl.clone();
        let tx_gpu = ctx.ui_tx.clone();
        let media_gpu = Rc::downgrade(&ctx.media);
        ctx.settings.hw_accel_check.connect_toggled(move |_| {
            lbl.set_text(&format_gpu_status_label_nonblocking());
            if conflux_media::is_hw_accel_enabled() {
                let bg_active = media_gpu.upgrade().is_some_and(|m| {
                    !matches!(
                        conflux_media::BackgroundEffect::from_key(
                            &m.borrow().settings.background_effect
                        ),
                        conflux_media::BackgroundEffect::Off
                    )
                });
                spawn_gpu_probe_refresh(tx_gpu.clone(), bg_active);
            }
        });
    }

    // 3. Download / Delete optional RVM MobileNetV3 model (GPL-3.0, SHA-256 verified)
    {
        let ctx_c = Rc::clone(ctx);
        ctx.settings
            .bg_adv
            .rvm_action_btn
            .connect_clicked(move |btn| {
                if is_rvm_model_installed() {
                    match delete_rvm_model() {
                        Ok(()) => {
                            ctx_c
                                .settings
                                .bg_adv
                                .rvm_status_lbl
                                .remove_css_class("error");
                            ctx_c
                                .settings
                                .bg_adv
                                .rvm_status_lbl
                                .set_text(&tr("settings.rvm_not_installed"));
                            btn.set_label(&tr("settings.rvm_download"));
                            btn.add_css_class("suggested-action");
                            if ctx_c.settings.bg_adv.seg_quality_dropdown.selected() == 2 {
                                ctx_c.settings.bg_adv.seg_quality_dropdown.set_selected(1);
                            }
                        }
                        Err(e) => {
                            ctx_c.settings.bg_adv.rvm_status_lbl.add_css_class("error");
                            ctx_c.settings.bg_adv.rvm_status_lbl.set_text(&e);
                        }
                    }
                    return;
                }

                // Start verified download on Tokio runtime
                btn.set_sensitive(false);
                ctx_c
                    .settings
                    .bg_adv
                    .rvm_status_lbl
                    .remove_css_class("error");
                ctx_c
                    .settings
                    .bg_adv
                    .rvm_status_lbl
                    .set_text(&tr("settings.rvm_downloading"));

                let status_w = ctx_c.settings.bg_adv.rvm_status_lbl.downgrade();
                let btn_w = btn.downgrade();
                let dd_w = ctx_c.settings.bg_adv.seg_quality_dropdown.downgrade();
                let rt = std::sync::Arc::clone(&ctx_c.rt);
                let (ev_tx, mut ev_rx) =
                    tokio::sync::mpsc::unbounded_channel::<Result<u64, Result<(), String>>>();
                rt.spawn(async move {
                    let prog_tx = ev_tx.clone();
                    let last_pct = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
                    let res = download_rvm_model(move |recv, total| {
                        let pct = ((recv * 100) / total.max(1)).min(100);
                        let prev = last_pct.load(std::sync::atomic::Ordering::Relaxed);
                        if pct >= prev + 5 || pct == 100 {
                            last_pct.store(pct, std::sync::atomic::Ordering::Relaxed);
                            let _ = prog_tx.send(Ok(pct));
                        }
                    })
                    .await;
                    let _ = ev_tx.send(Err(res.map(|_| ())));
                });
                glib::MainContext::default().spawn_local(async move {
                    while let Some(ev) = ev_rx.recv().await {
                        match ev {
                            Ok(pct) => {
                                if let Some(lbl) = status_w.upgrade() {
                                    lbl.set_text(&tr_fmt(
                                        "settings.rvm_progress",
                                        &[("pct", &pct.to_string())],
                                    ));
                                }
                            }
                            Err(res) => {
                                if let Some(b) = btn_w.upgrade() {
                                    b.set_sensitive(true);
                                    match res {
                                        Ok(()) => {
                                            b.set_label(&tr("settings.rvm_delete"));
                                            b.remove_css_class("suggested-action");
                                            if let Some(lbl) = status_w.upgrade() {
                                                lbl.remove_css_class("error");
                                                lbl.set_text(&tr("settings.rvm_installed"));
                                            }
                                            if let Some(dd) = dd_w.upgrade() {
                                                dd.set_selected(2);
                                            }
                                            set_global_segmentation_quality(
                                                SegmentationQuality::UltraRvm,
                                            );
                                        }
                                        Err(err) => {
                                            if let Some(lbl) = status_w.upgrade() {
                                                lbl.add_css_class("error");
                                                lbl.set_text(&tr_fmt(
                                                    "settings.rvm_download_failed",
                                                    &[("err", &err)],
                                                ));
                                            }
                                        }
                                    }
                                }
                                break;
                            }
                        }
                    }
                });
            });
    }
}
