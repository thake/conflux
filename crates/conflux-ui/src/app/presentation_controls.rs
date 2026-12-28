//! Presenter presentation slide navigation (Previous / Next) and file upload wiring.

use super::context::AppContext;
use crate::i18n::{tr, tr_fmt};
use crate::state::UiMsg;
use conflux_core::PresentationSlide;
use gtk4::gio;
use gtk4::prelude::*;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tracing::error;

/// Maximum presentation upload file size (matches BBB's 30 MiB `uploadSizeMax`).
const MAX_UPLOAD_BYTES: u64 = 30 * 1024 * 1024;

/// Updates the presenter slide toolbar counter (`1 / 5`) and Prev/Next button sensitivity.
pub(crate) fn sync_presentation_toolbar(ctx: &AppContext, slide: &PresentationSlide) {
    let total = slide.total_pages.max(1);
    let current = slide.page_num.clamp(1, total);
    ctx.meeting
        .pres_page_label
        .set_text(&format!("{current} / {total}"));
    ctx.meeting.pres_prev_btn.set_sensitive(current > 1);
    ctx.meeting.pres_next_btn.set_sensitive(current < total);
}

/// Resets the slide counter when the presentation is cleared.
pub(crate) fn reset_presentation_toolbar(ctx: &AppContext) {
    ctx.meeting.pres_page_label.set_text("1 / 1");
    ctx.meeting.pres_prev_btn.set_sensitive(false);
    ctx.meeting.pres_next_btn.set_sensitive(false);
}

/// Reads a local presentation file (PDF / PNG / JPEG / WebP / Office) and uploads it to the
/// active conferencing backend's [`conflux_core::PresentationController`].
pub(crate) fn upload_presentation_from_path(ctx: &Rc<AppContext>, path: PathBuf) {
    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("presentation.pdf")
        .to_string();

    match std::fs::metadata(&path) {
        Ok(meta) if meta.len() == 0 => {
            ctx.show_toast(&tr("presentation.upload_empty"), 4);
            return;
        }
        Ok(meta) if meta.len() > MAX_UPLOAD_BYTES => {
            ctx.show_toast(&tr("presentation.upload_too_large"), 4);
            return;
        }
        Err(e) => {
            ctx.show_toast(
                &tr_fmt("presentation.upload_failed", &[("err", &e.to_string())]),
                4,
            );
            return;
        }
        Ok(_) => {}
    }

    ctx.show_toast(&tr_fmt("presentation.uploading", &[("name", &filename)]), 4);

    let backend_slot = Arc::clone(&ctx.active_backend);
    let ui_tx = ctx.ui_tx.clone();
    let sgen = ctx.session_gen.load(Ordering::SeqCst);
    ctx.rt.spawn(async move {
        let read_res = tokio::task::spawn_blocking(move || std::fs::read(&path)).await;
        let bytes = match read_res {
            Ok(Ok(b)) => b,
            Ok(Err(e)) => {
                let _ = ui_tx
                    .send(UiMsg::SessionScoped {
                        session_gen: sgen,
                        msg: Box::new(UiMsg::ActionErrorToast(tr_fmt(
                            "presentation.upload_failed",
                            &[("err", &e.to_string())],
                        ))),
                    })
                    .await;
                return;
            }
            Err(e) => {
                let _ = ui_tx
                    .send(UiMsg::SessionScoped {
                        session_gen: sgen,
                        msg: Box::new(UiMsg::ActionErrorToast(tr_fmt(
                            "presentation.upload_failed",
                            &[("err", &e.to_string())],
                        ))),
                    })
                    .await;
                return;
            }
        };
        let controller = {
            let guard = backend_slot.lock().await;
            guard.as_ref().and_then(|b| b.presentation_controller())
        };
        let Some(ctrl) = controller else {
            let _ = ui_tx
                .send(UiMsg::SessionScoped {
                    session_gen: sgen,
                    msg: Box::new(UiMsg::ActionErrorToast(tr(
                        "presentation.upload_unsupported",
                    ))),
                })
                .await;
            return;
        };
        match ctrl.upload_presentation(filename.clone(), bytes).await {
            Ok(()) => {
                let _ = ui_tx
                    .send(UiMsg::SessionScoped {
                        session_gen: sgen,
                        msg: Box::new(UiMsg::ActionStatusToast(tr_fmt(
                            "presentation.uploaded",
                            &[("name", &filename)],
                        ))),
                    })
                    .await;
            }
            Err(e) => {
                error!(error = %e, "Failed to upload presentation");
                let _ = ui_tx
                    .send(UiMsg::SessionScoped {
                        session_gen: sgen,
                        msg: Box::new(UiMsg::ActionErrorToast(tr_fmt(
                            "presentation.upload_failed",
                            &[("err", &e.to_string())],
                        ))),
                    })
                    .await;
            }
        }
    });
}

fn trigger_slide_step(ctx: &Rc<AppContext>, delta: i32) {
    let target = {
        let slide_opt = ctx.active_slide_for_draw.borrow();
        let Some(sl) = slide_opt.as_ref() else {
            return;
        };
        let total = sl.total_pages.max(1);
        let next = (sl.page_num as i64 + i64::from(delta)).clamp(1, i64::from(total)) as u32;
        if next == sl.page_num {
            return;
        }
        next
    };

    let backend_slot = Arc::clone(&ctx.active_backend);
    let ui_tx = ctx.ui_tx.clone();
    let sgen = ctx.session_gen.load(Ordering::SeqCst);
    ctx.rt.spawn(async move {
        let controller = {
            let guard = backend_slot.lock().await;
            guard.as_ref().and_then(|b| b.presentation_controller())
        };
        if let Some(ctrl) = controller
            && let Err(e) = ctrl.set_slide_page(target).await
        {
            error!(error = %e, target_page = target, "Failed to change presentation slide");
            let _ = ui_tx
                .send(UiMsg::SessionScoped {
                    session_gen: sgen,
                    msg: Box::new(UiMsg::ActionErrorToast(format!("Slide switch failed: {e}"))),
                })
                .await;
        }
    });
}

pub(crate) fn wire_presentation_controls(ctx: &Rc<AppContext>) {
    {
        let ctx_c = Rc::clone(ctx);
        ctx.meeting.pres_prev_btn.connect_clicked(move |_| {
            trigger_slide_step(&ctx_c, -1);
        });
    }
    {
        let ctx_c = Rc::clone(ctx);
        ctx.meeting.pres_next_btn.connect_clicked(move |_| {
            trigger_slide_step(&ctx_c, 1);
        });
    }
    {
        let ctx_c = Rc::clone(ctx);
        ctx.meeting.pres_upload_btn.connect_clicked(move |_| {
            let filter = gtk4::FileFilter::new();
            filter.set_name(Some(&tr("presentation.file_filter")));
            for mime in [
                "application/pdf",
                "image/png",
                "image/jpeg",
                "image/webp",
                "image/svg+xml",
                "application/vnd.openxmlformats-officedocument.presentationml.presentation",
                "application/vnd.ms-powerpoint",
                "application/vnd.oasis.opendocument.presentation",
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
                "application/vnd.oasis.opendocument.text",
            ] {
                filter.add_mime_type(mime);
            }
            let filters = gio::ListStore::new::<gtk4::FileFilter>();
            filters.append(&filter);
            let dialog = gtk4::FileDialog::builder()
                .title(tr("presentation.upload_dialog_title"))
                .filters(&filters)
                .build();
            let ctx_cb = Rc::clone(&ctx_c);
            dialog.open(Some(&ctx_c.window), gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res
                    && let Some(path) = file.path()
                {
                    upload_presentation_from_path(&ctx_cb, path);
                }
            });
        });
    }
}
