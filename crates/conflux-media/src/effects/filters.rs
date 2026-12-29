use super::*;

pub(super) fn load_cover_rgba_bytes(
    bytes: &[u8],
    width: usize,
    height: usize,
) -> Result<Vec<u8>, String> {
    let img = image::load_from_memory(bytes).map_err(|e| e.to_string())?;
    let resized = img.resize_to_fill(
        width as u32,
        height as u32,
        image::imageops::FilterType::Triangle,
    );
    Ok(resized.to_rgba8().into_raw())
}

/// Renders a clean soft slate-to-indigo architectural gradient for the Minimal Gradient preset.
pub(super) fn render_minimal_gradient_rgba(width: usize, height: usize) -> Vec<u8> {
    let mut out = vec![0u8; width * height * 4];
    for y in 0..height {
        let fy = (y as f32) / (height.max(1) as f32);
        for x in 0..width {
            let fx = (x as f32) / (width.max(1) as f32);
            let t = (fx * 0.55 + fy * 0.45).clamp(0.0, 1.0);
            let r = (24.0 + t * 34.0) as u8;
            let g = (38.0 + t * 54.0) as u8;
            let b = (66.0 + t * 78.0) as u8;
            let idx = (y * width + x) * 4;
            out[idx] = r;
            out[idx + 1] = g;
            out[idx + 2] = b;
            out[idx + 3] = 255;
        }
    }
    out
}

/// Maximum on-disk file size accepted for custom virtual background images (20 MiB).
pub const MAX_BACKGROUND_IMAGE_BYTES: u64 = 20 * 1024 * 1024;

fn decode_validated_background_image(path: &Path) -> Result<image::DynamicImage, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("Cannot read image: {e}"))?;
    if meta.len() == 0 {
        return Err("Selected image file is empty".into());
    }
    if meta.len() > MAX_BACKGROUND_IMAGE_BYTES {
        return Err("Image exceeds the 20 MiB limit".into());
    }
    let mut reader = image::ImageReader::open(path).map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().map_err(|e| format!("Invalid image: {e}"))
}

/// Validates a custom virtual background image (PNG/JPEG/WebP) with strict size & dimension
/// limits (<= 20 MiB on disk, <= 4096×4096, <= 64 MiB decoded) and returns `(width, height)`.
pub fn validate_background_image(path: &Path) -> Result<(u32, u32), String> {
    let img = decode_validated_background_image(path)?;
    Ok((img.width(), img.height()))
}

/// Loads an image (PNG/JPEG/WebP) with strict decompression limits (<= 4096×4096, <= 64 MiB)
/// and center-crops/scales it to cover `width × height` RGBA.
pub(super) fn load_cover_rgba(path: &Path, width: usize, height: usize) -> Result<Vec<u8>, String> {
    let img = decode_validated_background_image(path)?;
    let resized = img.resize_to_fill(
        width as u32,
        height as u32,
        image::imageops::FilterType::Triangle,
    );
    Ok(resized.to_rgba8().into_raw())
}

/// Loads a cover-cropped RGBA thumbnail for a custom virtual background image using the same
/// decompression limits as the live video pipeline, returning `(rgba, orig_width, orig_height)`.
pub fn load_background_thumbnail_rgba(
    path: &Path,
    thumb_w: usize,
    thumb_h: usize,
) -> Result<(Vec<u8>, u32, u32), String> {
    let img = decode_validated_background_image(path)?;
    let (w, h) = (img.width(), img.height());
    let resized = img.resize_to_fill(
        thumb_w.max(1) as u32,
        thumb_h.max(1) as u32,
        image::imageops::FilterType::Triangle,
    );
    Ok((resized.to_rgba8().into_raw(), w, h))
}

/// Bilinearly upscales the `mask_w × mask_h` probability mask to `width × height` while
/// extracting a normalized BT.601 luminance guide `I` from the full-resolution camera frame.
#[allow(clippy::too_many_arguments)]
pub(super) fn upscale_mask_and_luma(
    rgba: &[u8],
    mask: &[f32],
    mask_w: usize,
    mask_h: usize,
    full_mask: &mut [f32],
    guide_luma: &mut [f32],
    x_lut: &mut Vec<(usize, usize, f32)>,
    width: usize,
    height: usize,
) {
    let sx_scale = (mask_w as f32) / (width as f32);
    let sy_scale = (mask_h as f32) / (height as f32);
    // Fold `1.0 / 255.0` directly into the BT.601 luma coefficients.
    const WR: f32 = 0.299 / 255.0;
    const WG: f32 = 0.587 / 255.0;
    const WB: f32 = 0.114 / 255.0;

    // Precompute horizontal bilinear weights into reusable scratch buffer (zero per-frame alloc).
    x_lut.clear();
    x_lut.reserve(width);
    for x in 0..width {
        let fx = (x as f32 + 0.5) * sx_scale - 0.5;
        let x0 = (fx.floor().max(0.0) as usize).min(mask_w - 1);
        let x1 = (x0 + 1).min(mask_w - 1);
        let wx = (fx - x0 as f32).clamp(0.0, 1.0);
        x_lut.push((x0, x1, wx));
    }

    for y in 0..height {
        let fy = (y as f32 + 0.5) * sy_scale - 0.5;
        let y0 = (fy.floor().max(0.0) as usize).min(mask_h - 1);
        let y1 = (y0 + 1).min(mask_h - 1);
        let wy = (fy - y0 as f32).clamp(0.0, 1.0);
        let row0 = &mask[y0 * mask_w..(y0 + 1) * mask_w];
        let row1 = &mask[y1 * mask_w..(y1 + 1) * mask_w];
        let out_row = y * width;
        let mask_row = &mut full_mask[out_row..out_row + width];
        let luma_row = &mut guide_luma[out_row..out_row + width];
        let rgba_row = &rgba[out_row * 4..(out_row + width) * 4];

        for (x, &(x0, x1, wx)) in x_lut.iter().enumerate() {
            let r00 = row0[x0];
            let r10 = row1[x0];
            let top = r00 + (row0[x1] - r00) * wx;
            let bot = r10 + (row1[x1] - r10) * wx;
            mask_row[x] = (top + (bot - top) * wy).clamp(0.0, 1.0);

            let c = x * 4;
            luma_row[x] = WR * f32::from(rgba_row[c])
                + WG * f32::from(rgba_row[c + 1])
                + WB * f32::from(rgba_row[c + 2]);
        }
    }
}

/// O(W × H) separable sliding-window mean filter on a single-channel `f32` plane.
/// Both horizontal AND vertical passes traverse memory in cache-friendly row-major order.
pub(super) fn box_mean_f32(
    src: &[f32],
    dst: &mut [f32],
    tmp: &mut Vec<f32>,
    col_sum: &mut Vec<f32>,
    width: usize,
    height: usize,
    radius: usize,
) {
    let n = width * height;
    if n == 0 || radius == 0 {
        dst[..n].copy_from_slice(&src[..n]);
        return;
    }
    tmp.resize(n, 0.0);
    let inv_win = 1.0 / (radius * 2 + 1) as f32;

    // Horizontal pass: src -> tmp (row-major)
    for y in 0..height {
        let srow = &src[y * width..(y + 1) * width];
        let trow = &mut tmp[y * width..(y + 1) * width];
        let mut sum = 0.0f32;
        for dx in -(radius as isize)..=(radius as isize) {
            let sx = dx.clamp(0, (width - 1) as isize) as usize;
            sum += srow[sx];
        }
        let last = width - 1;
        for (x, out) in trow.iter_mut().enumerate() {
            *out = sum * inv_win;
            let old_x = x.saturating_sub(radius);
            let new_x = (x + radius + 1).min(last);
            sum += srow[new_x] - srow[old_x];
        }
    }

    // Vertical pass: tmp -> dst (row-major using running `col_sum` row for sequential L1 access & SIMD)
    col_sum.clear();
    col_sum.resize(width, 0.0);
    let last_y = height - 1;
    for dy in -(radius as isize)..=(radius as isize) {
        let sy = dy.clamp(0, last_y as isize) as usize;
        let trow = &tmp[sy * width..(sy + 1) * width];
        for (acc, &v) in col_sum.iter_mut().zip(trow.iter()) {
            *acc += v;
        }
    }
    for y in 0..height {
        let drow = &mut dst[y * width..(y + 1) * width];
        let old_y = y.saturating_sub(radius);
        let new_y = (y + radius + 1).min(last_y);
        let old_row = &tmp[old_y * width..(old_y + 1) * width];
        let new_row = &tmp[new_y * width..(new_y + 1) * width];
        for x in 0..width {
            let acc = col_sum[x];
            drow[x] = acc * inv_win;
            col_sum[x] = acc + (new_row[x] - old_row[x]);
        }
    }
}

/// Fast O(W × H) Guided Image Filter (He et al.) that aligns the coarse segmentation probability
/// mask onto the full-resolution camera's real luminance edges while feathering flat regions.
/// For HD frames (`width >= 960 && height >= 540`), automatically uses He & Sun's Fast Guided
/// Filter (`s = 2` subsampled linear coefficients applied at full resolution) — 4× faster on CPU
/// with identical pixel-sharp full-resolution edge alignment.
pub(super) fn guided_filter_mask(
    guide: &[f32],
    mask: &mut [f32],
    s: &mut GuidedScratch,
    width: usize,
    height: usize,
    radius: usize,
    eps: f32,
) {
    let n = width * height;
    if n == 0 || radius == 0 {
        return;
    }
    if width >= 960 && height >= 540 {
        fast_guided_filter_half_res(guide, mask, s, width, height, radius, eps);
        return;
    }
    guided_filter_solve_ab(guide, mask, s, width, height, radius, eps);
    for i in 0..n {
        mask[i] = (s.corr_i[i] * guide[i] + s.corr_ip[i]).clamp(0.0, 1.0);
    }
}

fn guided_filter_solve_ab(
    guide: &[f32],
    mask: &[f32],
    s: &mut GuidedScratch,
    width: usize,
    height: usize,
    radius: usize,
    eps: f32,
) {
    let n = width * height;
    s.mean_i.resize(n, 0.0);
    s.mean_p.resize(n, 0.0);
    s.corr_i.resize(n, 0.0);
    s.corr_ip.resize(n, 0.0);
    s.a.resize(n, 0.0);
    s.b.resize(n, 0.0);

    box_mean_f32(
        guide,
        &mut s.mean_i,
        &mut s.tmp,
        &mut s.col_sum,
        width,
        height,
        radius,
    );
    box_mean_f32(
        mask,
        &mut s.mean_p,
        &mut s.tmp,
        &mut s.col_sum,
        width,
        height,
        radius,
    );

    // Reuse `a` and `b` temporarily to hold I*I and I*p
    for i in 0..n {
        let gi = guide[i];
        s.a[i] = gi * gi;
        s.b[i] = gi * mask[i];
    }
    box_mean_f32(
        &s.a,
        &mut s.corr_i,
        &mut s.tmp,
        &mut s.col_sum,
        width,
        height,
        radius,
    );
    box_mean_f32(
        &s.b,
        &mut s.corr_ip,
        &mut s.tmp,
        &mut s.col_sum,
        width,
        height,
        radius,
    );

    for i in 0..n {
        let mi = s.mean_i[i];
        let mp = s.mean_p[i];
        let var_i = (s.corr_i[i] - mi * mi).max(0.0);
        let cov_ip = s.corr_ip[i] - mi * mp;
        let ai = cov_ip / (var_i + eps);
        s.a[i] = ai;
        s.b[i] = mp - ai * mi;
    }

    // Reuse dead `corr_i` / `corr_ip` buffers for `mean_a` / `mean_b` (saves 2 full-frame f32 planes).
    box_mean_f32(
        &s.a,
        &mut s.corr_i,
        &mut s.tmp,
        &mut s.col_sum,
        width,
        height,
        radius,
    );
    box_mean_f32(
        &s.b,
        &mut s.corr_ip,
        &mut s.tmp,
        &mut s.col_sum,
        width,
        height,
        radius,
    );
}

fn fast_guided_filter_half_res(
    guide: &[f32],
    mask: &mut [f32],
    s: &mut GuidedScratch,
    width: usize,
    height: usize,
    radius: usize,
    eps: f32,
) {
    let sw = width / 2;
    let sh = height / 2;
    let sn = sw * sh;
    let mut sub_i = std::mem::take(&mut s.sub_i);
    let mut sub_p = std::mem::take(&mut s.sub_p);
    sub_i.resize(sn, 0.0);
    sub_p.resize(sn, 0.0);

    for sy in 0..sh {
        let r0 = (sy * 2) * width;
        let r1 = (sy * 2 + 1) * width;
        let out_row = sy * sw;
        for sx in 0..sw {
            let x0 = sx * 2;
            let x1 = x0 + 1;
            sub_i[out_row + sx] =
                0.25 * (guide[r0 + x0] + guide[r0 + x1] + guide[r1 + x0] + guide[r1 + x1]);
            sub_p[out_row + sx] =
                0.25 * (mask[r0 + x0] + mask[r0 + x1] + mask[r1 + x0] + mask[r1 + x1]);
        }
    }

    guided_filter_solve_ab(&sub_i, &sub_p, s, sw, sh, (radius / 2).max(1), eps);
    s.sub_i = sub_i;
    s.sub_p = sub_p;

    let ma = &s.corr_i;
    let mb = &s.corr_ip;
    for y in 0..height {
        let sy0 = (y / 2).min(sh - 1);
        let sy1 = (sy0 + 1).min(sh - 1);
        let wy = if (y & 1) == 0 { 0.25f32 } else { 0.75f32 };
        let wy0 = 1.0 - wy;
        let a_r0 = &ma[sy0 * sw..(sy0 + 1) * sw];
        let a_r1 = &ma[sy1 * sw..(sy1 + 1) * sw];
        let b_r0 = &mb[sy0 * sw..(sy0 + 1) * sw];
        let b_r1 = &mb[sy1 * sw..(sy1 + 1) * sw];
        let row = y * width;
        for x in 0..width {
            let sx0 = (x / 2).min(sw - 1);
            let sx1 = (sx0 + 1).min(sw - 1);
            let wx = if (x & 1) == 0 { 0.25f32 } else { 0.75f32 };
            let wx0 = 1.0 - wx;
            let a_val =
                (a_r0[sx0] * wx0 + a_r0[sx1] * wx) * wy0 + (a_r1[sx0] * wx0 + a_r1[sx1] * wx) * wy;
            let b_val =
                (b_r0[sx0] * wx0 + b_r0[sx1] * wx) * wy0 + (b_r1[sx0] * wx0 + b_r1[sx1] * wx) * wy;
            mask[row + x] = (a_val * guide[row + x] + b_val).clamp(0.0, 1.0);
        }
    }
}

/// Mask-weighted separable box blur: weights each pixel by `(1.0 - alpha)` so foreground
/// silhouette pixels (hair, skin, clothing) do not bleed outward as a halo into the blurred background.
#[allow(clippy::too_many_arguments)]
pub(super) fn masked_box_blur_rgba(
    src_rgba: &[u8],
    fg_mask: &[f32],
    dst_rgba: &mut [u8],
    accum: &mut Vec<f32>,
    tmp: &mut Vec<f32>,
    width: usize,
    height: usize,
    radius: usize,
) {
    let n = width * height;
    if n == 0 || radius == 0 {
        dst_rgba[..n * 4].copy_from_slice(&src_rgba[..n * 4]);
        return;
    }
    // 4 floats per pixel: [weighted_r, weighted_g, weighted_b, weight]
    accum.resize(n * 4, 0.0);
    tmp.resize(n * 4, 0.0);

    for (i, &fg) in fg_mask.iter().enumerate().take(n) {
        let w = (1.0 - fg).clamp(0.005, 1.0);
        let c = i * 4;
        accum[c] = f32::from(src_rgba[c]) * w;
        accum[c + 1] = f32::from(src_rgba[c + 1]) * w;
        accum[c + 2] = f32::from(src_rgba[c + 2]) * w;
        accum[c + 3] = w;
    }

    // Horizontal weighted sum: accum -> tmp (row-major)
    let stride = width * 4;
    let last_x = width - 1;
    for y in 0..height {
        let row = y * stride;
        let arow = &accum[row..row + stride];
        let trow = &mut tmp[row..row + stride];
        let (mut sr, mut sg, mut sb, mut sw) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
        for dx in -(radius as isize)..=(radius as isize) {
            let sx = dx.clamp(0, last_x as isize) as usize;
            let i = sx * 4;
            sr += arow[i];
            sg += arow[i + 1];
            sb += arow[i + 2];
            sw += arow[i + 3];
        }
        for x in 0..width {
            let out = x * 4;
            trow[out] = sr;
            trow[out + 1] = sg;
            trow[out + 2] = sb;
            trow[out + 3] = sw;

            let oi = x.saturating_sub(radius) * 4;
            let ni = (x + radius + 1).min(last_x) * 4;
            sr += arow[ni] - arow[oi];
            sg += arow[ni + 1] - arow[oi + 1];
            sb += arow[ni + 2] - arow[oi + 2];
            sw += arow[ni + 3] - arow[oi + 3];
        }
    }

    // Vertical weighted sum + normalization: tmp -> dst_rgba (row-major; reuse `accum[..stride]` as col_sum!)
    let col_sum = &mut accum[..stride];
    col_sum.fill(0.0);
    let last_y = height - 1;
    for dy in -(radius as isize)..=(radius as isize) {
        let sy = dy.clamp(0, last_y as isize) as usize;
        let trow = &tmp[sy * stride..(sy + 1) * stride];
        for (acc, &v) in col_sum.iter_mut().zip(trow.iter()) {
            *acc += v;
        }
    }
    for y in 0..height {
        let drow = &mut dst_rgba[y * stride..(y + 1) * stride];
        let old_y = y.saturating_sub(radius);
        let new_y = (y + radius + 1).min(last_y);
        let old_row = &tmp[old_y * stride..(old_y + 1) * stride];
        let new_row = &tmp[new_y * stride..(new_y + 1) * stride];
        for x in 0..width {
            let c = x * 4;
            let sr = col_sum[c];
            let sg = col_sum[c + 1];
            let sb = col_sum[c + 2];
            let sw = col_sum[c + 3];
            let inv = 1.0 / sw.max(1e-4);
            drow[c] = (sr * inv).clamp(0.0, 255.0) as u8;
            drow[c + 1] = (sg * inv).clamp(0.0, 255.0) as u8;
            drow[c + 2] = (sb * inv).clamp(0.0, 255.0) as u8;
            drow[c + 3] = 255;

            col_sum[c] = sr + (new_row[c] - old_row[c]);
            col_sum[c + 1] = sg + (new_row[c + 1] - old_row[c + 1]);
            col_sum[c + 2] = sb + (new_row[c + 2] - old_row[c + 2]);
            col_sum[c + 3] = sw + (new_row[c + 3] - old_row[c + 3]);
        }
    }
}

/// Blends foreground `rgba` over `bg_rgba` in place using the full-resolution alpha matte,
/// optionally mixing RVM's decontaminated foreground RGB near semi-transparent hair/edge pixels.
#[allow(clippy::too_many_arguments)]
pub(super) fn blend_with_full_mask_and_decontam(
    rgba: &mut [u8],
    bg_rgba: &[u8],
    full_mask: &[f32],
    decontam: Option<(&[u8], usize, usize)>,
    width: usize,
    height: usize,
) {
    let (dst_px, _) = rgba.as_chunks_mut::<4>();
    let (bg_px, _) = bg_rgba.as_chunks::<4>();
    if let Some((dfg, mw, mh)) = decontam
        && dfg.len() >= mw * mh * 4
        && width > 0
        && height > 0
    {
        let sx = mw as f32 / width as f32;
        let sy = mh as f32 / height as f32;
        for y in 0..height {
            let my = (((y as f32 + 0.5) * sy - 0.5).round().max(0.0) as usize).min(mh - 1);
            let row = y * width;
            let mrow = my * mw;
            for x in 0..width {
                let idx = row + x;
                let alpha = full_mask[idx];
                if alpha >= 0.999 {
                    continue;
                }
                let dst = &mut dst_px[idx];
                let bg = &bg_px[idx];
                if alpha <= 0.001 {
                    dst[0] = bg[0];
                    dst[1] = bg[1];
                    dst[2] = bg[2];
                    continue;
                }
                let mut fr = f32::from(dst[0]);
                let mut fg = f32::from(dst[1]);
                let mut fb = f32::from(dst[2]);
                if alpha < 0.96 {
                    let mx = (((x as f32 + 0.5) * sx - 0.5).round().max(0.0) as usize).min(mw - 1);
                    let mi = (mrow + mx) * 4;
                    let t = ((0.96 - alpha) / (0.96 - 0.45)).clamp(0.0, 1.0);
                    let ew = t * t * (3.0 - 2.0 * t);
                    fr += (f32::from(dfg[mi]) - fr) * ew;
                    fg += (f32::from(dfg[mi + 1]) - fg) * ew;
                    fb += (f32::from(dfg[mi + 2]) - fb) * ew;
                }
                let inv = 1.0 - alpha;
                dst[0] = (fr * alpha + f32::from(bg[0]) * inv) as u8;
                dst[1] = (fg * alpha + f32::from(bg[1]) * inv) as u8;
                dst[2] = (fb * alpha + f32::from(bg[2]) * inv) as u8;
            }
        }
        return;
    }
    for ((dst, bg), &alpha) in dst_px.iter_mut().zip(bg_px.iter()).zip(full_mask.iter()) {
        if alpha >= 1.0 {
            continue;
        }
        if alpha <= 0.0 {
            dst[0] = bg[0];
            dst[1] = bg[1];
            dst[2] = bg[2];
            continue;
        }
        let inv = 1.0 - alpha;
        dst[0] = (f32::from(dst[0]) * alpha + f32::from(bg[0]) * inv) as u8;
        dst[1] = (f32::from(dst[1]) * alpha + f32::from(bg[1]) * inv) as u8;
        dst[2] = (f32::from(dst[2]) * alpha + f32::from(bg[2]) * inv) as u8;
    }
}

/// O(W × H) separable horizontal + vertical box blur on an RGBA buffer (both passes row-major).
pub(super) fn box_blur_rgba(
    buf: &mut [u8],
    tmp: &mut [u8],
    col_sum: &mut Vec<u32>,
    width: usize,
    height: usize,
    radius: usize,
) {
    if radius == 0 || width == 0 || height == 0 {
        return;
    }
    let window = (radius * 2 + 1) as u32;
    let stride = width * 4;
    let last_x = width - 1;
    let last_y = height - 1;

    // Horizontal pass: buf -> tmp (row-major)
    for y in 0..height {
        let brow = &buf[y * stride..(y + 1) * stride];
        let trow = &mut tmp[y * stride..(y + 1) * stride];
        let mut sr: u32 = 0;
        let mut sg: u32 = 0;
        let mut sb: u32 = 0;
        for dx in -(radius as isize)..=(radius as isize) {
            let sx = dx.clamp(0, last_x as isize) as usize;
            let i = sx * 4;
            sr += u32::from(brow[i]);
            sg += u32::from(brow[i + 1]);
            sb += u32::from(brow[i + 2]);
        }
        for x in 0..width {
            let out = x * 4;
            trow[out] = (sr / window) as u8;
            trow[out + 1] = (sg / window) as u8;
            trow[out + 2] = (sb / window) as u8;
            trow[out + 3] = 255;

            let oi = x.saturating_sub(radius) * 4;
            let ni = (x + radius + 1).min(last_x) * 4;
            sr = sr + u32::from(brow[ni]) - u32::from(brow[oi]);
            sg = sg + u32::from(brow[ni + 1]) - u32::from(brow[oi + 1]);
            sb = sb + u32::from(brow[ni + 2]) - u32::from(brow[oi + 2]);
        }
    }

    // Vertical pass: tmp -> buf (row-major via 3*width running column sums in reusable scratch)
    col_sum.clear();
    col_sum.resize(width * 3, 0u32);
    for dy in -(radius as isize)..=(radius as isize) {
        let sy = dy.clamp(0, last_y as isize) as usize;
        let trow = &tmp[sy * stride..(sy + 1) * stride];
        for x in 0..width {
            let i = x * 4;
            let c = x * 3;
            col_sum[c] += u32::from(trow[i]);
            col_sum[c + 1] += u32::from(trow[i + 1]);
            col_sum[c + 2] += u32::from(trow[i + 2]);
        }
    }
    for y in 0..height {
        let brow = &mut buf[y * stride..(y + 1) * stride];
        let old_y = y.saturating_sub(radius);
        let new_y = (y + radius + 1).min(last_y);
        let old_row = &tmp[old_y * stride..(old_y + 1) * stride];
        let new_row = &tmp[new_y * stride..(new_y + 1) * stride];
        for x in 0..width {
            let i = x * 4;
            let c = x * 3;
            let sr = col_sum[c];
            let sg = col_sum[c + 1];
            let sb = col_sum[c + 2];
            brow[i] = (sr / window) as u8;
            brow[i + 1] = (sg / window) as u8;
            brow[i + 2] = (sb / window) as u8;
            brow[i + 3] = 255;

            col_sum[c] = sr + u32::from(new_row[i]) - u32::from(old_row[i]);
            col_sum[c + 1] = sg + u32::from(new_row[i + 1]) - u32::from(old_row[i + 1]);
            col_sum[c + 2] = sb + u32::from(new_row[i + 2]) - u32::from(old_row[i + 2]);
        }
    }
}

/// CPU fallback BT.601 limited-range tight-packed I420 -> RGBA8 conversion.
pub(super) fn i420_to_rgba_cpu(i420: &[u8], width: usize, height: usize, rgba_out: &mut Vec<u8>) {
    let y_plane = width * height;
    let half_w = width / 2;
    let uv_plane = half_w * (height / 2);
    if i420.len() < y_plane + 2 * uv_plane {
        return;
    }
    rgba_out.resize(y_plane * 4, 255);
    let u_src = &i420[y_plane..y_plane + uv_plane];
    let v_src = &i420[y_plane + uv_plane..y_plane + 2 * uv_plane];
    for y in 0..height {
        let y_row = y * width;
        let uv_row = (y / 2) * half_w;
        for x in 0..width {
            let yv = (f32::from(i420[y_row + x]) - 16.0) * (1.0 / 219.0);
            let uv_idx = uv_row + (x / 2);
            let uv = (f32::from(u_src[uv_idx]) - 128.0) * (1.0 / 224.0);
            let vv = (f32::from(v_src[uv_idx]) - 128.0) * (1.0 / 224.0);
            let c = (y_row + x) * 4;
            rgba_out[c] = ((yv + 1.402 * vv).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            rgba_out[c + 1] =
                ((yv - 0.344_136 * uv - 0.714_136 * vv).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            rgba_out[c + 2] = ((yv + 1.772 * uv).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            rgba_out[c + 3] = 255;
        }
    }
}

/// CPU fallback BT.601 limited-range RGBA8 -> tight-packed I420 conversion.
pub(super) fn rgba_to_i420_cpu(rgba: &[u8], width: usize, height: usize, i420_out: &mut [u8]) {
    let y_plane = width * height;
    let half_w = width / 2;
    let half_h = height / 2;
    let uv_plane = half_w * half_h;
    if rgba.len() < y_plane * 4 || i420_out.len() < y_plane + 2 * uv_plane {
        return;
    }
    let (y_dst, uv_rest) = i420_out.split_at_mut(y_plane);
    let (u_dst, v_rest) = uv_rest.split_at_mut(uv_plane);
    let v_dst = &mut v_rest[..uv_plane];

    for (i, y_out) in y_dst.iter_mut().enumerate().take(y_plane) {
        let c = i * 4;
        let r = f32::from(rgba[c]) * (1.0 / 255.0);
        let g = f32::from(rgba[c + 1]) * (1.0 / 255.0);
        let b = f32::from(rgba[c + 2]) * (1.0 / 255.0);
        *y_out =
            (16.0 + 219.0 * (0.299 * r + 0.587 * g + 0.114 * b) + 0.5).clamp(16.0, 235.0) as u8;
    }
    for cy in 0..half_h {
        let r0 = (cy * 2) * width;
        let r1 = (cy * 2 + 1) * width;
        let uv_row = cy * half_w;
        for cx in 0..half_w {
            let x = cx * 2;
            let p00 = (r0 + x) * 4;
            let p10 = (r0 + x + 1) * 4;
            let p01 = (r1 + x) * 4;
            let p11 = (r1 + x + 1) * 4;
            let inv = 1.0 / (4.0 * 255.0);
            let r = (f32::from(rgba[p00])
                + f32::from(rgba[p10])
                + f32::from(rgba[p01])
                + f32::from(rgba[p11]))
                * inv;
            let g = (f32::from(rgba[p00 + 1])
                + f32::from(rgba[p10 + 1])
                + f32::from(rgba[p01 + 1])
                + f32::from(rgba[p11 + 1]))
                * inv;
            let b = (f32::from(rgba[p00 + 2])
                + f32::from(rgba[p10 + 2])
                + f32::from(rgba[p01 + 2])
                + f32::from(rgba[p11 + 2]))
                * inv;
            let idx = uv_row + cx;
            u_dst[idx] = (128.0 + 224.0 * (-0.168_736 * r - 0.331_264 * g + 0.5 * b) + 0.5)
                .clamp(16.0, 240.0) as u8;
            v_dst[idx] = (128.0 + 224.0 * (0.5 * r - 0.418_688 * g - 0.081_312 * b) + 0.5)
                .clamp(16.0, 240.0) as u8;
        }
    }
}

/// Area-averaged box downsampling from RGBA `[0..255]` -> normalized RGB `[0.0..1.0]`
/// in either NCHW `[1, 3, mh, mw]` or NHWC `[1, mh, mw, 3]` layout.
pub(super) fn downsample_rgba_to_rgb_f32(
    rgba: &[u8],
    width: usize,
    height: usize,
    mw: usize,
    mh: usize,
    is_nchw: bool,
    input: &mut Vec<f32>,
) {
    let plane = mw * mh;
    input.resize(3 * plane, 0.0f32);
    let scale_x = width as f32 / mw as f32;
    let scale_y = height as f32 / mh as f32;
    let mut x_ranges = Vec::with_capacity(mw);
    for mx in 0..mw {
        let x_start = ((mx as f32) * scale_x).floor() as usize;
        let x_end = ((((mx + 1) as f32) * scale_x)
            .ceil()
            .min(width as f32)
            .max((x_start + 1) as f32) as usize)
            .min(width);
        x_ranges.push((x_start, x_end));
    }
    for my in 0..mh {
        let y_start = ((my as f32) * scale_y).floor() as usize;
        let y_end = ((((my + 1) as f32) * scale_y)
            .ceil()
            .min(height as f32)
            .max((y_start + 1) as f32) as usize)
            .min(height);
        let y_cnt = (y_end.saturating_sub(y_start)).max(1);
        let out_row = my * mw;
        for (mx, &(x_start, x_end)) in x_ranges.iter().enumerate() {
            let mut sr = 0u32;
            let mut sg = 0u32;
            let mut sb = 0u32;
            for sy in y_start..y_end {
                let row_off = sy * width * 4;
                for sx in x_start..x_end {
                    let px = row_off + sx * 4;
                    sr += u32::from(rgba[px]);
                    sg += u32::from(rgba[px + 1]);
                    sb += u32::from(rgba[px + 2]);
                }
            }
            let cnt = (y_cnt * (x_end.saturating_sub(x_start)).max(1)) as f32;
            let inv = 1.0 / (255.0 * cnt);
            let r = sr as f32 * inv;
            let g = sg as f32 * inv;
            let b = sb as f32 * inv;
            if is_nchw {
                let idx = out_row + mx;
                input[idx] = r;
                input[plane + idx] = g;
                input[2 * plane + idx] = b;
            } else {
                let idx = (out_row + mx) * 3;
                input[idx] = r;
                input[idx + 1] = g;
                input[idx + 2] = b;
            }
        }
    }
}
