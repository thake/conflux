use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;

pub(crate) fn capture_window_snapshot<W: IsA<gtk4::Widget> + IsA<gtk4::Native>>(
    window: &W,
    path: &std::path::Path,
) -> Result<(), String> {
    let w = window.width().max(220);
    let h = window.height().max(200);
    let paintable = gtk4::WidgetPaintable::new(Some(window));
    let main_ctx = glib::MainContext::default();
    let mut node = None;
    for attempt in 0..8 {
        if attempt > 0 {
            window.queue_draw();
            while main_ctx.pending() {
                main_ctx.iteration(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
            while main_ctx.pending() {
                main_ctx.iteration(false);
            }
        }
        let snapshot = gtk4::Snapshot::new();
        paintable.snapshot(&snapshot, w as f64, h as f64);
        if let Some(n) = snapshot.to_node() {
            node = Some(n);
            break;
        }
    }
    let node = node.ok_or_else(|| "WidgetPaintable produced empty RenderNode".to_string())?;
    let renderer = window
        .renderer()
        .ok_or_else(|| "Window has no active GSK renderer".to_string())?;
    let bounds = gtk4::graphene::Rect::new(0.0, 0.0, w as f32, h as f32);
    let texture = renderer.render_texture(&node, Some(&bounds));
    texture
        .save_to_png(path)
        .map_err(|e| format!("save_to_png failed: {e}"))?;
    Ok(())
}

/// Loads an AI-generated demo portrait from `crates/conflux-ui/assets/demo/<filename>`
/// for deterministic UI snapshots, falling back to a synthetic silhouette if missing.
pub(crate) fn load_demo_portrait(
    filename: &str,
    fallback_bg: [u8; 3],
    fallback_accent: [u8; 3],
) -> gdk::Texture {
    let manifest_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("assets/demo")
        .join(filename);
    if let Ok(tex) = gdk::Texture::from_filename(&manifest_path) {
        return tex;
    }
    make_demo_video_texture(640, 360, fallback_bg, fallback_accent).upcast()
}

/// Generates a synthetic webcam-like portrait silhouette texture for deterministic UI snapshots.
pub(crate) fn make_demo_video_texture(
    width: u32,
    height: u32,
    bg: [u8; 3],
    accent: [u8; 3],
) -> gdk::MemoryTexture {
    let mut rgba = vec![0u8; (width * height * 4) as usize];
    let cx = width as f32 * 0.5;
    let head_cy = height as f32 * 0.38;
    let head_r = height as f32 * 0.16;
    let body_cy = height as f32 * 0.92;
    let body_rx = width as f32 * 0.24;
    let body_ry = height as f32 * 0.36;

    for y in 0..height {
        let fy = y as f32 / height as f32;
        for x in 0..width {
            let dx = x as f32 - cx;
            let dy_h = y as f32 - head_cy;
            let in_head = (dx * dx + dy_h * dy_h) <= (head_r * head_r);
            let dy_b = y as f32 - body_cy;
            let in_body =
                (dx * dx) / (body_rx * body_rx) + (dy_b * dy_b) / (body_ry * body_ry) <= 1.0;

            let idx = ((y * width + x) * 4) as usize;
            if in_head || in_body {
                rgba[idx] = accent[0];
                rgba[idx + 1] = accent[1];
                rgba[idx + 2] = accent[2];
                rgba[idx + 3] = 255;
            } else {
                // Subtle vertical gradient background
                let shade = 0.78 + 0.35 * (1.0 - fy);
                rgba[idx] = ((bg[0] as f32 * shade).min(255.0)) as u8;
                rgba[idx + 1] = ((bg[1] as f32 * shade).min(255.0)) as u8;
                rgba[idx + 2] = ((bg[2] as f32 * shade).min(255.0)) as u8;
                rgba[idx + 3] = 255;
            }
        }
    }
    let bytes = glib::Bytes::from_owned(rgba);
    gdk::MemoryTexture::new(
        width as i32,
        height as i32,
        gdk::MemoryFormat::R8g8b8a8,
        &bytes,
        (width * 4) as usize,
    )
}

/// Generates a synthetic presentation slide texture for Side-by-Side & Focus snapshots.
pub(crate) fn make_demo_screen_texture(width: u32, height: u32) -> gdk::MemoryTexture {
    let mut rgba = vec![0u8; (width * height * 4) as usize];
    for y in 0..height {
        for x in 0..width {
            let idx = ((y * width + x) * 4) as usize;
            let color = if y < 88 {
                [28u8, 45, 74] // slide header bar
            } else if x > 80 && x < 540 && y > 150 && y < 600 {
                // left card
                if y < 210 {
                    [52, 118, 198]
                } else {
                    [242, 245, 250]
                }
            } else if x > 600 && x < 1200 && y > 150 && y < 600 {
                // right chart area with bars
                if (x > 660 && x < 740 && y > 360 && y < 560)
                    || (x > 790 && x < 870 && y > 280 && y < 560)
                    || (x > 920 && x < 1000 && y > 220 && y < 560)
                    || (x > 1050 && x < 1130 && y > 190 && y < 560)
                {
                    [58, 166, 134]
                } else {
                    [246, 248, 252]
                }
            } else {
                [228, 234, 242] // slide canvas
            };
            rgba[idx] = color[0];
            rgba[idx + 1] = color[1];
            rgba[idx + 2] = color[2];
            rgba[idx + 3] = 255;
        }
    }
    let bytes = glib::Bytes::from_owned(rgba);
    gdk::MemoryTexture::new(
        width as i32,
        height as i32,
        gdk::MemoryFormat::R8g8b8a8,
        &bytes,
        (width * 4) as usize,
    )
}
