//! Read-only presentation slide & whiteboard renderer (SVG/PNG/JPEG + Cairo -> GDK Texture).
//!
//! Renders protocol-agnostic [`conflux_core::PresentationSlide`] + [`conflux_core::WhiteboardShape`]
//! overlays onto a crisp 1280×720 texture. When `slide.image_bytes` is present (SVG, PNG, or JPEG
//! fetched from the conferencing server), it decodes and draws the slide background first and then
//! composites all `tldraw` / whiteboard vector shapes on top.

use conflux_core::{PresentationSlide, WhiteboardShapeKind};
use gtk4::cairo;
use gtk4::gdk;
use gtk4::gdk::prelude::GdkCairoContextExt;
use gtk4::gdk_pixbuf;
use gtk4::gdk_pixbuf::prelude::PixbufLoaderExt;
use gtk4::glib;
use gtk4::prelude::*;
use std::cell::RefCell;

struct CachedSlidePixbuf {
    presentation_id: String,
    page_num: u32,
    target_w: i32,
    target_h: i32,
    bytes: std::sync::Arc<[u8]>,
    pixbuf: gdk_pixbuf::Pixbuf,
}

thread_local! {
    static SLIDE_PIXBUF_CACHE: RefCell<Option<CachedSlidePixbuf>> = const { RefCell::new(None) };
}

/// Drops any cached decoded slide `Pixbuf` and its raw SVG/image `Arc<[u8]>` so memory is
/// reclaimed immediately when leaving a meeting or clearing a presentation.
pub fn clear_slide_pixbuf_cache() {
    SLIDE_PIXBUF_CACHE.with(|c| {
        *c.borrow_mut() = None;
    });
}

#[cfg(any(debug_assertions, feature = "test-harness"))]
pub(crate) fn has_cached_slide_pixbuf() -> bool {
    SLIDE_PIXBUF_CACHE.with(|c| c.borrow().is_some())
}

fn decode_slide_pixbuf_cached(
    presentation_id: &str,
    page_num: u32,
    bytes: &std::sync::Arc<[u8]>,
    target_w: i32,
    target_h: i32,
) -> Option<gdk_pixbuf::Pixbuf> {
    if let Some(cached) = SLIDE_PIXBUF_CACHE.with(|c| {
        let g = c.borrow();
        g.as_ref().and_then(|entry| {
            if entry.presentation_id == presentation_id
                && entry.page_num == page_num
                && entry.target_w == target_w
                && entry.target_h == target_h
                && std::sync::Arc::ptr_eq(&entry.bytes, bytes)
            {
                Some(entry.pixbuf.clone())
            } else {
                None
            }
        })
    }) {
        return Some(cached);
    }

    let pixbuf = decode_slide_pixbuf(bytes, target_w, target_h)?;
    SLIDE_PIXBUF_CACHE.with(|c| {
        *c.borrow_mut() = Some(CachedSlidePixbuf {
            presentation_id: presentation_id.to_string(),
            page_num,
            target_w,
            target_h,
            bytes: std::sync::Arc::clone(bytes),
            pixbuf: pixbuf.clone(),
        });
    });
    Some(pixbuf)
}

const MAX_SLIDE_INPUT_DIM: i32 = 8192;

fn sniff_allowed_slide_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    let head = std::str::from_utf8(&bytes[..bytes.len().min(512)]).ok()?;
    let trimmed = head.trim_start_matches('\u{feff}').trim_start();
    if trimmed.starts_with("<svg")
        || trimmed.starts_with("<?xml")
        || trimmed.starts_with("<!DOCTYPE svg")
    {
        return Some("image/svg+xml");
    }
    None
}

fn decode_slide_pixbuf(bytes: &[u8], target_w: i32, target_h: i32) -> Option<gdk_pixbuf::Pixbuf> {
    let mime = sniff_allowed_slide_mime(bytes)?;
    let loader = gdk_pixbuf::PixbufLoader::with_mime_type(mime).ok()?;
    let rejected = std::rc::Rc::new(std::cell::Cell::new(false));
    let rejected_cb = std::rc::Rc::clone(&rejected);
    loader.connect_size_prepared(move |l, img_w, img_h| {
        if img_w <= 0 || img_h <= 0 || img_w > MAX_SLIDE_INPUT_DIM || img_h > MAX_SLIDE_INPUT_DIM {
            rejected_cb.set(true);
            l.set_size(1, 1);
            return;
        }
        if target_w > 0 && target_h > 0 {
            let scale = (target_w as f64 / img_w as f64).min(target_h as f64 / img_h as f64);
            let scaled_w = ((img_w as f64) * scale).round().max(1.0) as i32;
            let scaled_h = ((img_h as f64) * scale).round().max(1.0) as i32;
            l.set_size(scaled_w, scaled_h);
        }
    });
    loader.write(bytes).ok()?;
    loader.close().ok()?;
    if rejected.get() {
        return None;
    }
    loader.pixbuf()
}

#[cfg(any(test, debug_assertions))]
pub(crate) fn render_presentation_slide_texture(slide: &PresentationSlide) -> Option<gdk::Texture> {
    render_presentation_slide_texture_for_widget(slide, None)
}

pub(crate) fn render_presentation_slide_texture_for_widget(
    slide: &PresentationSlide,
    widget: Option<&gtk4::Widget>,
) -> Option<gdk::Texture> {
    let monitor = widget
        .and_then(|w| {
            let surf = w.native().and_then(|n| n.surface())?;
            w.display().monitor_at_surface(&surf)
        })
        .or_else(|| {
            gdk::Display::default()
                .and_then(|d| d.monitors().item(0))
                .and_then(|o| o.downcast::<gdk::Monitor>().ok())
        });
    let display_scale = monitor
        .map(|m| crate::desktop_env::monitor_fractional_scale(&m).clamp(1.0, 2.0))
        .unwrap_or_else(|| {
            widget
                .map(|w| f64::from(w.scale_factor().max(1)))
                .unwrap_or(1.0)
        });
    // Render crisp 1920x1080 on 125%+ fractional & HiDPI displays while preserving 1280x720 logic.
    let render_scale: f64 = if display_scale >= 1.25 { 1.5 } else { 1.0 };
    let w = (1280.0 * render_scale).round() as i32;
    let h = (720.0 * render_scale).round() as i32;
    let header_h = (46.0 * render_scale).round() as i32;
    let content_h = h - header_h;
    let stride = cairo::Format::ARgb32.stride_for_width(w as u32).ok()? as usize;
    let buf = vec![0u8; stride * (h as usize)];
    let surface =
        cairo::ImageSurface::create_for_data(buf, cairo::Format::ARgb32, w, h, stride as i32)
            .ok()?;

    {
        let cr = cairo::Context::new(&surface).ok()?;

        // Crisp white slide fallback background
        cr.set_source_rgb(0.97, 0.98, 0.99);
        let _ = cr.paint();

        // Track the actual slide content rect `(area_x, area_y, area_w, area_h)` so normalized
        // `0..1` annotations and pointer drawing align accurately on 4:3 / portrait A4 slides too.
        let (area_x, area_y, area_w, area_h) = if let Some(bytes) =
            slide.image_bytes.as_ref().and_then(|b| b.as_arc())
            && let Some(pixbuf) = decode_slide_pixbuf_cached(
                &slide.presentation_id,
                slide.page_num,
                &bytes,
                w,
                content_h,
            ) {
            let pw = pixbuf.width() as f64;
            let ph = pixbuf.height() as f64;
            let dx = ((w as f64 - pw) * 0.5).max(0.0);
            let dy = header_h as f64 + ((content_h as f64 - ph) * 0.5).max(0.0);
            cr.set_source_pixbuf(&pixbuf, dx, dy);
            let _ = cr.paint();
            (dx, dy, pw.max(1.0), ph.max(1.0))
        } else {
            // Subtle grid dots when no raster/SVG slide background is attached
            cr.set_source_rgba(0.75, 0.80, 0.86, 0.35);
            for gx in (40..w).step_by(40) {
                for gy in ((header_h + 24)..h).step_by(40) {
                    cr.rectangle(gx as f64, gy as f64, 2.0, 2.0);
                }
            }
            let _ = cr.fill();
            if slide.width > 1.0 && slide.height > 1.0 {
                let scale = (w as f64 / slide.width).min(content_h as f64 / slide.height);
                let sw = (slide.width * scale).max(1.0);
                let sh = (slide.height * scale).max(1.0);
                (
                    ((w as f64 - sw) * 0.5).max(0.0),
                    header_h as f64 + ((content_h as f64 - sh) * 0.5).max(0.0),
                    sw,
                    sh,
                )
            } else {
                (0.0, header_h as f64, w as f64, content_h as f64)
            }
        };
        LAST_WHITEBOARD_RECT.with(|r| r.set((w as f64, h as f64, area_x, area_y, area_w, area_h)));

        // Top slide title bar
        cr.set_source_rgb(0.11, 0.17, 0.28);
        cr.rectangle(0.0, 0.0, w as f64, header_h as f64);
        let _ = cr.fill();

        cr.set_source_rgb(0.95, 0.97, 1.0);
        let header = format!(
            "{}  ·  Slide {} / {}",
            slide.presentation_name, slide.page_num, slide.total_pages
        );
        // Use PangoCairo for full Unicode / CJK / RTL / Emoji shaping & fontconfig fallback.
        let header_layout = pangocairo::functions::create_layout(&cr);
        let mut header_font = gtk4::pango::FontDescription::from_string("Sans Bold");
        header_font.set_absolute_size(18.0 * render_scale * f64::from(gtk4::pango::SCALE));
        header_layout.set_font_description(Some(&header_font));
        header_layout.set_text(&header);
        let (lw, lh) = header_layout.pixel_size();
        let tx = ((w as f64 - f64::from(lw)) * 0.5).max(16.0 * render_scale);
        let ty = ((header_h as f64 - f64::from(lh)) * 0.5).max(4.0);
        cr.move_to(tx, ty);
        pangocairo::functions::show_layout(&cr, &header_layout);

        for shape in &slide.annotations {
            if !shape.color.r.is_finite()
                || !shape.color.g.is_finite()
                || !shape.color.b.is_finite()
                || !shape.color.a.is_finite()
                || !shape.stroke_width.is_finite()
            {
                continue;
            }
            cr.set_source_rgba(
                shape.color.r.clamp(0.0, 1.0),
                shape.color.g.clamp(0.0, 1.0),
                shape.color.b.clamp(0.0, 1.0),
                shape.color.a.clamp(0.0, 1.0),
            );
            cr.set_line_width((shape.stroke_width * render_scale).clamp(1.5, 48.0 * render_scale));
            cr.set_line_cap(cairo::LineCap::Round);
            cr.set_line_join(cairo::LineJoin::Round);

            match &shape.kind {
                WhiteboardShapeKind::Rectangle { x, y, w: rw, h: rh } => {
                    if !x.is_finite() || !y.is_finite() || !rw.is_finite() || !rh.is_finite() {
                        continue;
                    }
                    let (x, y, rw, rh) = (
                        x.clamp(-2.0, 3.0),
                        y.clamp(-2.0, 3.0),
                        rw.clamp(-3.0, 3.0),
                        rh.clamp(-3.0, 3.0),
                    );
                    cr.rectangle(
                        area_x + x * area_w,
                        area_y + y * area_h,
                        rw * area_w,
                        rh * area_h,
                    );
                    let _ = cr.stroke();
                }
                WhiteboardShapeKind::Ellipse { cx, cy, rx, ry } => {
                    if !cx.is_finite() || !cy.is_finite() || !rx.is_finite() || !ry.is_finite() {
                        continue;
                    }
                    let (cx, cy) = (cx.clamp(-2.0, 3.0), cy.clamp(-2.0, 3.0));
                    let _ = cr.save();
                    cr.translate(area_x + cx * area_w, area_y + cy * area_h);
                    cr.scale(
                        (rx * area_w).clamp(1.0, 4096.0),
                        (ry * area_h).clamp(1.0, 4096.0),
                    );
                    cr.arc(0.0, 0.0, 1.0, 0.0, std::f64::consts::TAU);
                    let _ = cr.restore();
                    let _ = cr.stroke();
                }
                WhiteboardShapeKind::Line { x1, y1, x2, y2 } => {
                    if !x1.is_finite() || !y1.is_finite() || !x2.is_finite() || !y2.is_finite() {
                        continue;
                    }
                    cr.move_to(
                        area_x + x1.clamp(-2.0, 3.0) * area_w,
                        area_y + y1.clamp(-2.0, 3.0) * area_h,
                    );
                    cr.line_to(
                        area_x + x2.clamp(-2.0, 3.0) * area_w,
                        area_y + y2.clamp(-2.0, 3.0) * area_h,
                    );
                    let _ = cr.stroke();
                }
                WhiteboardShapeKind::Polyline { points } => {
                    let mut valid = points
                        .iter()
                        .copied()
                        .filter(|(px, py)| px.is_finite() && py.is_finite())
                        .map(|(px, py)| (px.clamp(-2.0, 3.0), py.clamp(-2.0, 3.0)));
                    if let Some((x0, y0)) = valid.next() {
                        cr.move_to(area_x + x0 * area_w, area_y + y0 * area_h);
                        for (px, py) in valid {
                            cr.line_to(area_x + px * area_w, area_y + py * area_h);
                        }
                        let _ = cr.stroke();
                    }
                }
                WhiteboardShapeKind::Text { x, y, text } => {
                    if !x.is_finite() || !y.is_finite() {
                        continue;
                    }
                    let layout = pangocairo::functions::create_layout(&cr);
                    let mut font = gtk4::pango::FontDescription::from_string("Sans Bold");
                    font.set_absolute_size(24.0 * render_scale * f64::from(gtk4::pango::SCALE));
                    layout.set_font_description(Some(&font));
                    layout.set_text(text);
                    cr.move_to(
                        area_x + x.clamp(-2.0, 3.0) * area_w,
                        area_y + y.clamp(-2.0, 3.0) * area_h,
                    );
                    pangocairo::functions::show_layout(&cr, &layout);
                }
            }
        }
    }

    surface.flush();
    // Move the owned Cairo backing buffer directly into `glib::Bytes` (eliminates 3.68 MB copy/stroke).
    let data = surface.take_data().ok()?;
    let bytes = glib::Bytes::from_owned(data);
    Some(
        gdk::MemoryTexture::new(
            w,
            h,
            gdk::MemoryFormat::B8g8r8a8Premultiplied,
            &bytes,
            stride,
        )
        .into(),
    )
}

pub(crate) const WHITEBOARD_TEX_W: f64 = 1280.0;
pub(crate) const WHITEBOARD_TEX_H: f64 = 720.0;
pub(crate) const WHITEBOARD_HEADER_H: f64 = 46.0;

thread_local! {
    static LAST_WHITEBOARD_RECT: std::cell::Cell<(f64, f64, f64, f64, f64, f64)> =
        const {
            std::cell::Cell::new((
                WHITEBOARD_TEX_W,
                WHITEBOARD_TEX_H,
                0.0,
                WHITEBOARD_HEADER_H,
                WHITEBOARD_TEX_W,
                WHITEBOARD_TEX_H - WHITEBOARD_HEADER_H,
            ))
        };
}

/// Same as [`map_widget_point_to_whiteboard`], returning `None` when `(px, py)` falls outside the
/// rendered slide content rectangle (e.g. in the 46 px header bar or letterbox margins) so
/// stray drags outside the canvas never submit clamped border strokes.
pub(crate) fn map_widget_point_to_whiteboard_checked(
    px: f64,
    py: f64,
    widget_w: f64,
    widget_h: f64,
) -> Option<(f64, f64)> {
    if widget_w <= 1.0 || widget_h <= 1.0 {
        return None;
    }
    let (tex_w, tex_h, area_x, area_y, area_w, area_h) =
        LAST_WHITEBOARD_RECT.with(std::cell::Cell::get);
    let scale = (widget_w / tex_w.max(1.0)).min(widget_h / tex_h.max(1.0));
    if scale <= 0.0 {
        return None;
    }
    let drawn_w = tex_w * scale;
    let drawn_h = tex_h * scale;
    let off_x = (widget_w - drawn_w) * 0.5;
    let off_y = (widget_h - drawn_h) * 0.5;
    let tex_x = (px - off_x) / scale;
    let tex_y = (py - off_y) / scale;
    if tex_x < area_x || tex_x > area_x + area_w || tex_y < area_y || tex_y > area_y + area_h {
        return None;
    }
    let nx = ((tex_x - area_x) / area_w.max(1.0)).clamp(0.0, 1.0);
    let ny = ((tex_y - area_y) / area_h.max(1.0)).clamp(0.0, 1.0);
    Some((nx, ny))
}

/// Maps a pointer coordinate `(px, py)` inside a `ContentFit::Contain` `gtk4::Picture` of size
/// `(widget_w, widget_h)` displaying the rendered whiteboard texture (1280×720 or HiDPI 1920×1080)
/// into normalized `[0.0, 1.0]` slide canvas coordinates matching the last rendered slide rect.
pub(crate) fn map_widget_point_to_whiteboard(
    px: f64,
    py: f64,
    widget_w: f64,
    widget_h: f64,
) -> (f64, f64) {
    if widget_w <= 1.0 || widget_h <= 1.0 {
        return (0.0, 0.0);
    }
    let (tex_w, tex_h, area_x, area_y, area_w, area_h) =
        LAST_WHITEBOARD_RECT.with(std::cell::Cell::get);
    let scale = (widget_w / tex_w.max(1.0)).min(widget_h / tex_h.max(1.0));
    if scale <= 0.0 {
        return (0.0, 0.0);
    }
    let drawn_w = tex_w * scale;
    let drawn_h = tex_h * scale;
    let off_x = (widget_w - drawn_w) * 0.5;
    let off_y = (widget_h - drawn_h) * 0.5;
    let tex_x = (px - off_x) / scale;
    let tex_y = (py - off_y) / scale;
    let nx = ((tex_x - area_x) / area_w.max(1.0)).clamp(0.0, 1.0);
    let ny = ((tex_y - area_y) / area_h.max(1.0)).clamp(0.0, 1.0);
    (nx, ny)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whiteboard_pointer_mapping_accounts_for_contain_letterbox_and_header() {
        let (nx, ny) = map_widget_point_to_whiteboard(640.0, 46.0, 1280.0, 720.0);
        assert!((nx - 0.5).abs() < 1e-6);
        assert!(ny.abs() < 1e-6, "y=46 must map to ny=0.0, got {ny}");

        let (nx2, ny2) = map_widget_point_to_whiteboard(320.0, 203.0, 640.0, 720.0);
        assert!((nx2 - 0.5).abs() < 1e-6);
        assert!(
            ny2.abs() < 1e-6,
            "letterboxed top edge must map to 0.0, got {ny2}"
        );
        let (_, ny3) = map_widget_point_to_whiteboard(320.0, 540.0, 640.0, 720.0);
        assert!(
            (ny3 - 1.0).abs() < 1e-6,
            "letterboxed bottom edge must map to 1.0, got {ny3}"
        );
    }
}
