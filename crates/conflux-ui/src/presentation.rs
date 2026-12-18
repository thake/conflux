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

fn decode_slide_pixbuf(bytes: &[u8], target_w: i32, target_h: i32) -> Option<gdk_pixbuf::Pixbuf> {
    let loader = gdk_pixbuf::PixbufLoader::new();
    loader.set_size(target_w, target_h);
    loader.write(bytes).ok()?;
    loader.close().ok()?;
    loader.pixbuf()
}

pub(crate) fn render_presentation_slide_texture(slide: &PresentationSlide) -> gdk::Texture {
    let w = 1280i32;
    let h = 720i32;
    let header_h = 46i32;
    let content_h = h - header_h;
    let mut surface =
        cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).expect("cairo image surface");

    {
        let cr = cairo::Context::new(&surface).expect("cairo context");

        // Crisp white slide fallback background
        cr.set_source_rgb(0.97, 0.98, 0.99);
        let _ = cr.paint();

        // If the backend provided actual slide bytes (SVG/PNG/JPEG), render them scaled cleanly
        if let Some(ref bytes) = slide.image_bytes
            && let Some(pixbuf) = decode_slide_pixbuf(bytes, w, content_h)
        {
            let dx = ((w - pixbuf.width()) as f64 * 0.5).max(0.0);
            let dy = header_h as f64 + ((content_h - pixbuf.height()) as f64 * 0.5).max(0.0);
            cr.set_source_pixbuf(&pixbuf, dx, dy);
            let _ = cr.paint();
        } else {
            // Subtle grid dots when no raster/SVG slide background is attached
            cr.set_source_rgba(0.75, 0.80, 0.86, 0.35);
            for gx in (40..w).step_by(40) {
                for gy in ((header_h + 24)..h).step_by(40) {
                    cr.rectangle(gx as f64, gy as f64, 2.0, 2.0);
                }
            }
            let _ = cr.fill();
        }

        // Top slide title bar
        cr.set_source_rgb(0.11, 0.17, 0.28);
        cr.rectangle(0.0, 0.0, w as f64, header_h as f64);
        let _ = cr.fill();

        cr.set_source_rgb(0.95, 0.97, 1.0);
        cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
        cr.set_font_size(18.0);
        let header = format!(
            "{}  ·  Slide {} / {}  (Read-Only Whiteboard)",
            slide.presentation_name, slide.page_num, slide.total_pages
        );
        let tx = cr
            .text_extents(&header)
            .map(|ext| ((w as f64 - ext.width()) * 0.5).max(160.0))
            .unwrap_or(180.0);
        cr.move_to(tx, 29.0);
        let _ = cr.show_text(&header);

        // Render all normalized whiteboard shapes in the content area below the header
        let area_x = 0.0;
        let area_y = header_h as f64;
        let area_w = w as f64;
        let area_h = content_h as f64;

        for shape in &slide.annotations {
            cr.set_source_rgba(
                shape.color.r,
                shape.color.g,
                shape.color.b,
                shape.color.a,
            );
            cr.set_line_width(shape.stroke_width.max(1.5));
            cr.set_line_cap(cairo::LineCap::Round);
            cr.set_line_join(cairo::LineJoin::Round);

            match &shape.kind {
                WhiteboardShapeKind::Rectangle { x, y, w: rw, h: rh } => {
                    cr.rectangle(
                        area_x + x * area_w,
                        area_y + y * area_h,
                        rw * area_w,
                        rh * area_h,
                    );
                    let _ = cr.stroke();
                }
                WhiteboardShapeKind::Ellipse { cx, cy, rx, ry } => {
                    let _ = cr.save();
                    cr.translate(area_x + cx * area_w, area_y + cy * area_h);
                    cr.scale((rx * area_w).max(1.0), (ry * area_h).max(1.0));
                    cr.arc(0.0, 0.0, 1.0, 0.0, std::f64::consts::TAU);
                    let _ = cr.restore();
                    let _ = cr.stroke();
                }
                WhiteboardShapeKind::Line { x1, y1, x2, y2 } => {
                    cr.move_to(area_x + x1 * area_w, area_y + y1 * area_h);
                    cr.line_to(area_x + x2 * area_w, area_y + y2 * area_h);
                    let _ = cr.stroke();
                }
                WhiteboardShapeKind::Polyline { points } => {
                    if let Some((x0, y0)) = points.first() {
                        cr.move_to(area_x + x0 * area_w, area_y + y0 * area_h);
                        for (px, py) in points.iter().skip(1) {
                            cr.line_to(area_x + px * area_w, area_y + py * area_h);
                        }
                        let _ = cr.stroke();
                    }
                }
                WhiteboardShapeKind::Text { x, y, text } => {
                    cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
                    cr.set_font_size(24.0);
                    cr.move_to(area_x + x * area_w, area_y + y * area_h + 22.0);
                    let _ = cr.show_text(text);
                }
            }
        }
    }

    surface.flush();
    let stride = surface.stride() as usize;
    let data = surface.data().expect("cairo surface data").to_vec();
    let bytes = glib::Bytes::from_owned(data);
    gdk::MemoryTexture::new(
        w,
        h,
        gdk::MemoryFormat::B8g8r8a8Premultiplied,
        &bytes,
        stride,
    )
    .into()
}
