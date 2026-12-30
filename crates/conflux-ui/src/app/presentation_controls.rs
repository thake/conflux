//! Presenter presentation slide navigation (Previous / Next) and file upload wiring.

use super::context::AppContext;
use crate::i18n::{tr, tr_fmt};
use crate::state::UiMsg;
use conflux_core::PresentationSlide;
use gtk4::gio;
use gtk4::prelude::*;
use std::cell::RefCell;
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
            let guard = backend_slot.read().await;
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
        let m = ctx.media.borrow();
        let Some(sl) = m.active_slide_for_draw.as_ref() else {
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
        if let Some(backend) = backend_slot.read().await.as_ref()
            && let Err(e) = backend
                .send_command(conflux_core::MeetingCommand::SetSlidePage(target))
                .await
            && !matches!(e, conflux_core::CoreError::UnsupportedCapability { .. })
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
        let upload_btn = ctx.meeting.pres_upload_btn.clone();
        ctx.meeting
            .pres_more_upload_btn
            .connect_clicked(move |_| upload_btn.emit_clicked());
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

    // Interactive Whiteboard Drawing toolbar & drag gesture
    {
        let wb_colors = [
            ("● Red", conflux_core::WhiteboardColor::RED),
            ("● Blue", conflux_core::WhiteboardColor::BLUE),
            ("● Black", conflux_core::WhiteboardColor::BLACK),
        ];
        let media_color_btn = Rc::clone(&ctx.media);
        ctx.meeting.wb_color_btn.connect_clicked(move |btn| {
            let next = {
                let mut m = media_color_btn.borrow_mut();
                let next = (m.wb_color_idx + 1) % wb_colors.len();
                m.wb_color_idx = next;
                next
            };
            btn.set_label(wb_colors[next].0);
        });

        let media_for_clear = Rc::clone(&ctx.media);
        let backend_clear = Arc::clone(&ctx.active_backend);
        let tx_clear = ctx.ui_tx.clone();
        let sgen_wb_c = Arc::clone(&ctx.session_gen);
        let rt_clear = Arc::clone(&ctx.rt);
        ctx.meeting.wb_clear_btn.connect_clicked(move |_| {
            let info = media_for_clear
                .borrow()
                .active_slide_for_draw
                .as_ref()
                .map(|sl| {
                    let ids: Vec<String> = sl.annotations.iter().map(|a| a.id.clone()).collect();
                    (sl.page_id.clone(), ids)
                });
            if let Some((page_id, ids)) = info
                && !ids.is_empty()
            {
                let b = Arc::clone(&backend_clear);
                let tx_clear = tx_clear.clone();
                let sgen = sgen_wb_c.load(Ordering::SeqCst);
                rt_clear.spawn(async move {
                    if let Some(backend) = b.read().await.as_ref()
                        && let Err(e) = backend
                            .send_command(conflux_core::MeetingCommand::DeleteAnnotations {
                                page_id,
                                annotation_ids: ids,
                            })
                            .await
                        && !matches!(e, conflux_core::CoreError::UnsupportedCapability { .. })
                    {
                        error!(error = %e, "Failed to clear whiteboard annotations");
                        let _ = tx_clear
                            .send(UiMsg::SessionScoped {
                                session_gen: sgen,
                                msg: Box::new(UiMsg::ActionErrorToast(format!(
                                    "Clear whiteboard failed: {e}"
                                ))),
                            })
                            .await;
                    }
                });
            }
        });

        // Switch cursor to crosshair whenever whiteboard drawing mode is enabled.
        {
            let vid_cur = ctx.meeting.video_picture.clone();
            ctx.meeting.wb_draw_toggle_btn.connect_toggled(move |btn| {
                vid_cur.set_cursor_from_name(if btn.is_active() {
                    Some("crosshair")
                } else {
                    None
                });
            });
        }

        let drag = gtk4::GestureDrag::new();
        let stroke_pts: Rc<RefCell<Vec<(f64, f64)>>> = Rc::new(RefCell::new(Vec::new()));
        let stroke_origin: Rc<RefCell<(f64, f64)>> = Rc::new(RefCell::new((0.0, 0.0)));
        let last_preview_ms: Rc<std::cell::Cell<u64>> = Rc::new(std::cell::Cell::new(0));
        let preview_epoch = std::time::Instant::now();
        let draw_toggle_b = ctx.meeting.wb_draw_toggle_btn.clone();
        let can_draw_b = Rc::clone(&ctx.can_whiteboard_draw);
        let media_draw_b = Rc::clone(&ctx.media);
        let vid_pic_b = ctx.meeting.video_picture.clone();
        let pts_begin = Rc::clone(&stroke_pts);
        let orig_begin = Rc::clone(&stroke_origin);
        drag.connect_drag_begin(move |gesture, sx, sy| {
            pts_begin.borrow_mut().clear();
            let m = media_draw_b.borrow();
            if !draw_toggle_b.is_active()
                || !can_draw_b.get()
                || m.hide_whiteboard
                || !m.stage_is_whiteboard
            {
                return;
            }
            drop(m);
            let w = vid_pic_b.width().max(1) as f64;
            let h = vid_pic_b.height().max(1) as f64;
            let Some(start_pt) =
                crate::presentation::map_widget_point_to_whiteboard_checked(sx, sy, w, h)
            else {
                return;
            };
            // Claim the sequence so zoomed ScrolledWindow kinetic scrolling does not steal strokes.
            gesture.set_state(gtk4::EventSequenceState::Claimed);
            *orig_begin.borrow_mut() = (sx, sy);
            pts_begin.borrow_mut().push(start_pt);
        });
        let draw_toggle_u = ctx.meeting.wb_draw_toggle_btn.clone();
        let can_draw_u = Rc::clone(&ctx.can_whiteboard_draw);
        let media_draw_u = Rc::clone(&ctx.media);
        let vid_pic_u = ctx.meeting.video_picture.clone();
        let pts_upd = Rc::clone(&stroke_pts);
        let orig_upd = Rc::clone(&stroke_origin);
        let preview_ms_u = Rc::clone(&last_preview_ms);
        drag.connect_drag_update(move |_, ox, oy| {
            let m = media_draw_u.borrow();
            if !draw_toggle_u.is_active()
                || !can_draw_u.get()
                || m.hide_whiteboard
                || !m.stage_is_whiteboard
            {
                return;
            }
            drop(m);
            let (sx, sy) = *orig_upd.borrow();
            let w = vid_pic_u.width().max(1) as f64;
            let h = vid_pic_u.height().max(1) as f64;
            let mut pts = pts_upd.borrow_mut();
            if pts.is_empty() {
                return;
            }
            if pts.len() < 512 {
                pts.push(crate::presentation::map_widget_point_to_whiteboard(
                    sx + ox,
                    sy + oy,
                    w,
                    h,
                ));
            }
            // Render a live local ink preview throttled to ~30 Hz so presenters never draw blind.
            let now_ms = preview_epoch.elapsed().as_millis() as u64;
            if pts.len() >= 2 && now_ms.saturating_sub(preview_ms_u.get()) >= 33 {
                preview_ms_u.set(now_ms);
                let m = media_draw_u.borrow();
                if let Some(base_slide) = m.active_slide_for_draw.as_ref() {
                    let mut preview_slide = base_slide.clone();
                    let color = match m.wb_color_idx % 3 {
                        1 => conflux_core::WhiteboardColor::BLUE,
                        2 => conflux_core::WhiteboardColor::BLACK,
                        _ => conflux_core::WhiteboardColor::RED,
                    };
                    drop(m);
                    preview_slide
                        .annotations
                        .push(conflux_core::WhiteboardShape {
                            id: "__local_preview__".into(),
                            color,
                            stroke_width: 3.5,
                            kind: conflux_core::WhiteboardShapeKind::Polyline {
                                points: pts.clone(),
                            },
                        });
                    if let Some(tex) =
                        crate::presentation::render_presentation_slide_texture_for_widget(
                            &preview_slide,
                            Some(vid_pic_u.upcast_ref()),
                        )
                    {
                        vid_pic_u.set_paintable(Some(&tex));
                    }
                }
            }
        });
        let draw_toggle_e = ctx.meeting.wb_draw_toggle_btn.clone();
        let can_draw_e = Rc::clone(&ctx.can_whiteboard_draw);
        let media_draw_e = Rc::clone(&ctx.media);
        let vid_pic_e = ctx.meeting.video_picture.clone();
        let pts_end = Rc::clone(&stroke_pts);
        let backend_draw = Arc::clone(&ctx.active_backend);
        let tx_draw = ctx.ui_tx.clone();
        let sgen_wb_d = Arc::clone(&ctx.session_gen);
        let rt_draw = Arc::clone(&ctx.rt);
        let restore_clean_slide = |media_ref: &Rc<RefCell<crate::state::MediaState>>,
                                   vid_pic: &gtk4::Picture| {
            if let Some(clean_slide) = media_ref.borrow().active_slide_for_draw.as_ref()
                && let Some(tex) = crate::presentation::render_presentation_slide_texture_for_widget(
                    clean_slide,
                    Some(vid_pic.upcast_ref()),
                )
            {
                vid_pic.set_paintable(Some(&tex));
            }
        };
        {
            let pts_cancel = Rc::clone(&stroke_pts);
            let media_cancel = Rc::clone(&ctx.media);
            let vid_cancel = ctx.meeting.video_picture.clone();
            drag.connect_cancel(move |_, _| {
                if !pts_cancel.borrow_mut().is_empty() {
                    pts_cancel.borrow_mut().clear();
                    if let Some(clean_slide) = media_cancel.borrow().active_slide_for_draw.as_ref()
                        && let Some(tex) =
                            crate::presentation::render_presentation_slide_texture_for_widget(
                                clean_slide,
                                Some(vid_cancel.upcast_ref()),
                            )
                    {
                        vid_cancel.set_paintable(Some(&tex));
                    }
                }
            });
        }
        drag.connect_drag_end(move |_, _, _| {
            let points = std::mem::take(&mut *pts_end.borrow_mut());
            let (draw_ok, page_id_opt, wb_color_idx) = {
                let m = media_draw_e.borrow();
                (
                    draw_toggle_e.is_active()
                        && can_draw_e.get()
                        && !m.hide_whiteboard
                        && m.stage_is_whiteboard,
                    m.active_slide_for_draw.as_ref().map(|s| s.page_id.clone()),
                    m.wb_color_idx,
                )
            };
            if !draw_ok {
                if points.len() >= 2 {
                    restore_clean_slide(&media_draw_e, &vid_pic_e);
                }
                return;
            }
            if points.len() < 2 {
                return;
            }
            let Some(page_id) = page_id_opt else {
                return;
            };
            let color = match wb_color_idx % 3 {
                1 => conflux_core::WhiteboardColor::BLUE,
                2 => conflux_core::WhiteboardColor::BLACK,
                _ => conflux_core::WhiteboardColor::RED,
            };
            let shape_id = {
                use std::hash::{BuildHasher, Hasher};
                const ALPHABET: &[u8] =
                    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_-";
                let mut out = String::with_capacity(27);
                out.push_str("shape:");
                let mut acc: u128 = 0;
                for _ in 0..2 {
                    let h = std::collections::hash_map::RandomState::new()
                        .build_hasher()
                        .finish();
                    acc = (acc << 64) | u128::from(h);
                }
                for _ in 0..21 {
                    out.push(ALPHABET[(acc & 63) as usize] as char);
                    acc >>= 6;
                }
                out
            };
            let shape = conflux_core::WhiteboardShape {
                id: shape_id,
                color,
                stroke_width: 3.5,
                kind: conflux_core::WhiteboardShapeKind::Polyline { points },
            };
            let b = Arc::clone(&backend_draw);
            let tx_draw = tx_draw.clone();
            let sgen = sgen_wb_d.load(Ordering::SeqCst);
            let (ok_tx, ok_rx) = tokio::sync::oneshot::channel::<bool>();
            let media_err = Rc::clone(&media_draw_e);
            let vid_err = vid_pic_e.downgrade();
            gtk4::glib::spawn_future_local(async move {
                if !ok_rx.await.unwrap_or(false)
                    && let Some(vp) = vid_err.upgrade()
                    && let Some(clean_slide) = media_err.borrow().active_slide_for_draw.as_ref()
                    && let Some(tex) =
                        crate::presentation::render_presentation_slide_texture_for_widget(
                            clean_slide,
                            Some(vp.upcast_ref()),
                        )
                {
                    vp.set_paintable(Some(&tex));
                }
            });
            rt_draw.spawn(async move {
                let mut submitted = false;
                if let Some(backend) = b.read().await.as_ref() {
                    match backend
                        .send_command(conflux_core::MeetingCommand::SubmitAnnotation {
                            page_id,
                            shape,
                        })
                        .await
                    {
                        Ok(()) => submitted = true,
                        Err(conflux_core::CoreError::UnsupportedCapability { .. }) => {}
                        Err(e) => {
                            error!(error = %e, "Failed to submit whiteboard drawing stroke");
                            let _ = tx_draw
                                .send(UiMsg::SessionScoped {
                                    session_gen: sgen,
                                    msg: Box::new(UiMsg::ActionErrorToast(format!(
                                        "Whiteboard stroke failed: {e}"
                                    ))),
                                })
                                .await;
                        }
                    }
                }
                let _ = ok_tx.send(submitted);
            });
        });
        ctx.meeting.video_picture.add_controller(drag);
    }
}
