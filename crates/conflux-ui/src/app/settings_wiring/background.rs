//! Background blur, built-in virtual presets, and validated custom background image picker
//! with thumbnail preview, filename badge, error feedback, and one-click Clear.

use crate::app::context::AppContext;
use crate::i18n::{tr, tr_fmt};
use conflux_media::{BackgroundEffect, BackgroundPreset, load_background_thumbnail_rgba};
use gtk4::CheckButton;
use gtk4::gdk;
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use std::path::{Path, PathBuf};
use std::rc::Rc;

const THUMB_W: usize = 96;
const THUMB_H: usize = 54;

fn render_thumb_texture(rgba: Vec<u8>) -> gdk::Texture {
    let bytes = glib::Bytes::from_owned(rgba);
    gdk::MemoryTexture::new(
        THUMB_W as i32,
        THUMB_H as i32,
        gdk::MemoryFormat::R8g8b8a8,
        &bytes,
        THUMB_W * 4,
    )
    .into()
}

fn effect_to_index(eff: &BackgroundEffect) -> usize {
    match eff {
        BackgroundEffect::Off => 0,
        BackgroundEffect::SoftBlur => 1,
        BackgroundEffect::StrongBlur => 2,
        BackgroundEffect::Preset(BackgroundPreset::ModernOffice) => 3,
        BackgroundEffect::Preset(BackgroundPreset::WarmStudio) => 4,
        BackgroundEffect::Preset(BackgroundPreset::MinimalGradient) => 5,
        BackgroundEffect::Image(_) => 6,
    }
}

fn update_custom_preview_card(ctx: &AppContext, path: &Path) -> Result<(), String> {
    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("image")
        .to_string();
    match load_background_thumbnail_rgba(path, THUMB_W, THUMB_H) {
        Ok((rgba, w, h)) => {
            let tex = render_thumb_texture(rgba);
            ctx.settings.bg_custom_thumb.set_paintable(Some(&tex));
            ctx.settings.bg_custom_thumb.set_visible(true);
            ctx.settings.bg_custom_name_lbl.remove_css_class("error");
            ctx.settings
                .bg_custom_name_lbl
                .set_text(&format!("{fname} ({w}×{h})"));
            ctx.settings.bg_custom_card.set_visible(true);
            Ok(())
        }
        Err(err) => {
            ctx.settings
                .bg_custom_thumb
                .set_paintable(None::<&gdk::Paintable>);
            ctx.settings.bg_custom_thumb.set_visible(false);
            ctx.settings.bg_custom_name_lbl.add_css_class("error");
            ctx.settings
                .bg_custom_name_lbl
                .set_text(&tr_fmt("settings.bg_invalid_image", &[("err", &err)]));
            ctx.settings.bg_custom_card.set_visible(true);
            Err(err)
        }
    }
}

/// Validates and activates a custom virtual background image from `path`.
/// If validation/decoding fails, the previous active [`BackgroundEffect`] is preserved and an
/// inline error is displayed in Settings.
pub(crate) fn apply_custom_background_image(ctx: &AppContext, path: PathBuf) -> Result<(), String> {
    let res = update_custom_preview_card(ctx, &path);
    let radios = [
        &ctx.settings.bg_off_radio,
        &ctx.settings.bg_soft_radio,
        &ctx.settings.bg_strong_radio,
        &ctx.settings.bg_office_radio,
        &ctx.settings.bg_studio_radio,
        &ctx.settings.bg_grad_radio,
        &ctx.settings.bg_custom_radio,
    ];
    if let Err(err) = res {
        let cur_idx = effect_to_index(&BackgroundEffect::from_key(
            &ctx.media.borrow().settings.background_effect,
        ));
        if let Some(r) = radios.get(cur_idx)
            && !r.is_active()
        {
            r.set_active(true);
        }
        if ctx.prejoin.prejoin_bg_dropdown.selected() != cur_idx as u32 {
            ctx.prejoin.prejoin_bg_dropdown.set_selected(cur_idx as u32);
        }
        ctx.prejoin.prejoin_bg_browse_btn.set_visible(cur_idx == 6);
        return Err(err);
    }

    let eff = BackgroundEffect::Image(path);
    {
        let mut m = ctx.media.borrow_mut();
        if let Ok(mut guard) = m.background_effect.write() {
            *guard = eff.clone();
        }
        m.settings.background_effect = eff.as_key();
        if m.persist_settings {
            m.settings.save();
        }
    }
    ctx.settings.bg_custom_radio.set_active(true);
    if ctx.prejoin.prejoin_bg_dropdown.selected() != 6 {
        ctx.prejoin.prejoin_bg_dropdown.set_selected(6);
    }
    ctx.prejoin.prejoin_bg_browse_btn.set_visible(true);
    Ok(())
}

pub(crate) fn wire_background_settings(ctx: &Rc<AppContext>) {
    // Hydrate saved custom image preview card on startup if one was persisted.
    if let BackgroundEffect::Image(ref saved_path) = ctx.settings.initial_bg_effect {
        let _ = update_custom_preview_card(ctx, saved_path);
    }

    {
        let wire_bg = |btn: &CheckButton, eff: BackgroundEffect, dd_idx: u32| {
            let ctx_c = Rc::clone(ctx);
            btn.connect_toggled(move |b| {
                if !b.is_active() {
                    return;
                }
                {
                    let mut m = ctx_c.media.borrow_mut();
                    if let Ok(mut guard) = m.background_effect.write() {
                        *guard = eff.clone();
                    }
                    m.settings.background_effect = eff.as_key();
                    if m.persist_settings {
                        m.settings.save();
                    }
                }
                if ctx_c.prejoin.prejoin_bg_dropdown.selected() != dd_idx {
                    ctx_c.prejoin.prejoin_bg_dropdown.set_selected(dd_idx);
                }
                ctx_c.prejoin.prejoin_bg_browse_btn.set_visible(false);
            });
        };
        wire_bg(&ctx.settings.bg_off_radio, BackgroundEffect::Off, 0);
        wire_bg(&ctx.settings.bg_soft_radio, BackgroundEffect::SoftBlur, 1);
        wire_bg(
            &ctx.settings.bg_strong_radio,
            BackgroundEffect::StrongBlur,
            2,
        );
        wire_bg(
            &ctx.settings.bg_office_radio,
            BackgroundEffect::Preset(BackgroundPreset::ModernOffice),
            3,
        );
        wire_bg(
            &ctx.settings.bg_studio_radio,
            BackgroundEffect::Preset(BackgroundPreset::WarmStudio),
            4,
        );
        wire_bg(
            &ctx.settings.bg_grad_radio,
            BackgroundEffect::Preset(BackgroundPreset::MinimalGradient),
            5,
        );
    }

    {
        let ctx_c = Rc::clone(ctx);
        ctx.settings.bg_custom_radio.connect_toggled(move |b| {
            if !b.is_active() {
                return;
            }
            let existing =
                BackgroundEffect::from_key(&ctx_c.media.borrow().settings.background_effect);
            if let BackgroundEffect::Image(ref path) = existing {
                if update_custom_preview_card(&ctx_c, path).is_ok() {
                    let m = ctx_c.media.borrow();
                    if let Ok(mut guard) = m.background_effect.write() {
                        *guard = existing;
                    }
                    ctx_c.prejoin.prejoin_bg_browse_btn.set_visible(true);
                } else {
                    ctx_c.settings.bg_browse_btn.emit_clicked();
                }
            } else {
                ctx_c.settings.bg_browse_btn.emit_clicked();
            }
        });
    }

    {
        let ctx_c = Rc::clone(ctx);
        ctx.settings.bg_custom_clear_btn.connect_clicked(move |_| {
            ctx_c
                .settings
                .bg_custom_thumb
                .set_paintable(None::<&gdk::Paintable>);
            ctx_c.settings.bg_custom_name_lbl.set_text("");
            ctx_c.settings.bg_custom_name_lbl.remove_css_class("error");
            ctx_c.settings.bg_custom_card.set_visible(false);
            ctx_c.prejoin.prejoin_bg_browse_btn.set_visible(false);
            ctx_c.settings.bg_off_radio.set_active(true);
        });
    }

    {
        let browse_btn = ctx.settings.bg_browse_btn.clone();
        ctx.prejoin.prejoin_bg_browse_btn.connect_clicked(move |_| {
            browse_btn.emit_clicked();
        });
    }

    {
        let ctx_c = Rc::clone(ctx);
        ctx.settings.bg_browse_btn.connect_clicked(move |_| {
            let filter = gtk4::FileFilter::new();
            filter.set_name(Some(&tr("settings.bg_image_filter")));
            filter.add_mime_type("image/png");
            filter.add_mime_type("image/jpeg");
            filter.add_mime_type("image/webp");
            let filters = gio::ListStore::new::<gtk4::FileFilter>();
            filters.append(&filter);
            let dialog = gtk4::FileDialog::builder()
                .title(tr("settings.bg_dialog_title"))
                .filters(&filters)
                .build();
            let ctx_cb = Rc::clone(&ctx_c);
            let parent_win: gtk4::Window = if ctx_c.settings.window.is_visible() {
                ctx_c.settings.window.clone()
            } else {
                ctx_c.window.clone().upcast()
            };
            dialog.open(Some(&parent_win), gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res
                    && let Some(path) = file.path()
                {
                    let _ = apply_custom_background_image(&ctx_cb, path);
                } else {
                    // Cancelled: revert radio + dropdown back to the active BackgroundEffect
                    let cur_idx = effect_to_index(&BackgroundEffect::from_key(
                        &ctx_cb.media.borrow().settings.background_effect,
                    ));
                    let radios = [
                        &ctx_cb.settings.bg_off_radio,
                        &ctx_cb.settings.bg_soft_radio,
                        &ctx_cb.settings.bg_strong_radio,
                        &ctx_cb.settings.bg_office_radio,
                        &ctx_cb.settings.bg_studio_radio,
                        &ctx_cb.settings.bg_grad_radio,
                        &ctx_cb.settings.bg_custom_radio,
                    ];
                    if let Some(r) = radios.get(cur_idx)
                        && !r.is_active()
                    {
                        r.set_active(true);
                    }
                    if ctx_cb.prejoin.prejoin_bg_dropdown.selected() != cur_idx as u32 {
                        ctx_cb
                            .prejoin
                            .prejoin_bg_dropdown
                            .set_selected(cur_idx as u32);
                    }
                    ctx_cb
                        .prejoin
                        .prejoin_bg_browse_btn
                        .set_visible(cur_idx == 6);
                }
            });
        });
    }
}
