// Conflux unified Vulkan GPU compute shaders (WGSL via wgpu, sharing tract-wgpu's Device/Queue):
// 1. `ingest_rgba`: GPU-direct RGBA8 -> NCHW/NHWC F16/F32 downsample into tract-wgpu input tensor.
// 2. `ema_mask`: Unpacks tract-wgpu output mask (F16/F32, 1-ch or 2-ch) + motion-adaptive EMA in VRAM.
// 3. `refine_mask`: Chroma-aware full-RGB Joint Bilateral mask upsampling + smoothstep shaping.
// 4. `masked_blur_h` + `masked_blur_v`: Half-resolution halo-free mask-weighted Gaussian blur (8x fewer taps).
// 5. `composite`: Full-res alpha compositing reading bilinear half-res blur (or full-res VBG) + zero-readback
//    RVM foreground RGB color decontamination directly from tract-wgpu's F16/F32 output buffer.

struct Params {
    width: u32,
    height: u32,
    mask_w: u32,
    mask_h: u32,
    radius: u32,
    blur_radius: u32,
    is_blur: u32,
    has_decontam_fg: u32,
    lo: f32,
    hi: f32,
    sigma_color: f32,
    blur_w: u32,
    blur_h: u32,
    /// Bit 0: raw mask/fgr (or ingest) is F16 (else F32); Bit 1: raw mask is 2-ch [bg, fg];
    /// Bit 2: apply temporal EMA; Bit 3: EMA has valid prev frame; Bit 4: ingest is NCHW (else NHWC);
    /// Bit 5: RVM direct-mask mode (sample raw_model_mask directly in blur/composite, skipping ema & refine);
    /// Bit 6: 2-ch mask is planar NCHW `[1, 2, H, W]` (else interleaved NHWC `[1, H, W, 2]`).
    flags: u32,
    _pad0: u32,
    _pad1: u32,
}

// Group 0 (6 storage buffers + 1 uniform): frame-sized persistent buffers.
// Note: when `is_blur != 0`, `bg_rgba` stores the half-resolution (`blur_w x blur_h`) blurred background,
// keeping total storage buffers <= 8 per stage (standard WebGPU/Vulkan limit on all adapters).
@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var<storage, read> src_rgba: array<u32>;
@group(0) @binding(2) var<storage, read_write> coarse_mask: array<f32>;
@group(0) @binding(3) var<storage, read_write> refined_mask: array<f32>;
@group(0) @binding(4) var<storage, read_write> blur_tmp: array<vec4<f32>>;
@group(0) @binding(5) var<storage, read_write> bg_rgba: array<u32>;
@group(0) @binding(6) var<storage, read_write> out_rgba: array<u32>;

// Group 1 for post-processing (2 RO storage buffers -> 6 + 2 = 8 total):
// Direct zero-copy bindings to tract-wgpu's output VRAM buffers (`pha`/mask and `fgr`).
@group(1) @binding(0) var<storage, read> raw_model_mask: array<u32>;
@group(1) @binding(1) var<storage, read> raw_decontam_fg: array<u32>;

fn unpack_rgba(p: u32) -> vec3<f32> {
    let r = f32(p & 0xFFu) * (1.0 / 255.0);
    let g = f32((p >> 8u) & 0xFFu) * (1.0 / 255.0);
    let b = f32((p >> 16u) & 0xFFu) * (1.0 / 255.0);
    return vec3<f32>(r, g, b);
}

fn pack_rgba(rgb: vec3<f32>) -> u32 {
    let r = u32(clamp(rgb.x * 255.0 + 0.5, 0.0, 255.0));
    let g = u32(clamp(rgb.y * 255.0 + 0.5, 0.0, 255.0));
    let b = u32(clamp(rgb.z * 255.0 + 0.5, 0.0, 255.0));
    return r | (g << 8u) | (b << 16u) | (0xFFu << 24u);
}

fn read_raw_mask(elem_idx: u32, is_f16: bool) -> f32 {
    if (is_f16) {
        let pair = unpack2x16float(raw_model_mask[elem_idx >> 1u]);
        return select(pair.x, pair.y, (elem_idx & 1u) != 0u);
    }
    return bitcast<f32>(raw_model_mask[elem_idx]);
}

fn read_raw_fgr(elem_idx: u32, is_f16: bool) -> f32 {
    if (is_f16) {
        let pair = unpack2x16float(raw_decontam_fg[elem_idx >> 1u]);
        return select(pair.x, pair.y, (elem_idx & 1u) != 0u);
    }
    return bitcast<f32>(raw_decontam_fg[elem_idx]);
}

fn sample_raw_mask_bilinear(x: u32, y: u32, is_f16: bool) -> f32 {
    let fx = (f32(x) + 0.5) * (f32(params.mask_w) / f32(params.width)) - 0.5;
    let fy = (f32(y) + 0.5) * (f32(params.mask_h) / f32(params.height)) - 0.5;
    let x0 = u32(clamp(floor(fx), 0.0, f32(params.mask_w - 1u)));
    let y0 = u32(clamp(floor(fy), 0.0, f32(params.mask_h - 1u)));
    let x1 = min(x0 + 1u, params.mask_w - 1u);
    let y1 = min(y0 + 1u, params.mask_h - 1u);
    let wx = clamp(fx - f32(x0), 0.0, 1.0);
    let wy = clamp(fy - f32(y0), 0.0, 1.0);
    let m00 = clamp(read_raw_mask(y0 * params.mask_w + x0, is_f16), 0.0, 1.0);
    let m10 = clamp(read_raw_mask(y0 * params.mask_w + x1, is_f16), 0.0, 1.0);
    let m01 = clamp(read_raw_mask(y1 * params.mask_w + x0, is_f16), 0.0, 1.0);
    let m11 = clamp(read_raw_mask(y1 * params.mask_w + x1, is_f16), 0.0, 1.0);
    return clamp(mix(mix(m00, m10, wx), mix(m01, m11, wx), wy), 0.0, 1.0);
}

fn get_alpha(x: u32, y: u32) -> f32 {
    if ((params.flags & 32u) != 0u) {
        return sample_raw_mask_bilinear(x, y, (params.flags & 1u) != 0u);
    }
    return refined_mask[y * params.width + x];
}

// Pass 0b: Unpack tract-wgpu's GPU-resident output mask (F16 or F32, 1-ch or 2-ch) into coarse_mask
// and apply motion-adaptive temporal EMA in VRAM (zero GPU->CPU readback!).
@compute @workgroup_size(16, 16)
fn ema_mask(@builtin(global_invocation_id) gid: vec3<u32>) {
    let x = gid.x;
    let y = gid.y;
    if (x >= params.mask_w || y >= params.mask_h) {
        return;
    }
    let idx = y * params.mask_w + x;
    let is_f16 = (params.flags & 1u) != 0u;
    let is_two_ch = (params.flags & 2u) != 0u;
    let do_ema = (params.flags & 4u) != 0u;
    let has_prev = (params.flags & 8u) != 0u;
    let is_planar_two_ch = (params.flags & 64u) != 0u;

    var prob = 0.0;
    if (is_two_ch) {
        let plane = params.mask_w * params.mask_h;
        let bg = select(read_raw_mask(idx * 2u, is_f16), read_raw_mask(idx, is_f16), is_planar_two_ch);
        let fg = select(
            read_raw_mask(idx * 2u + 1u, is_f16),
            read_raw_mask(plane + idx, is_f16),
            is_planar_two_ch,
        );
        if (fg >= 0.0 && fg <= 1.0 && abs(bg + fg - 1.0) < 0.05) {
            prob = fg;
        } else {
            let max_v = max(bg, fg);
            let ef = exp(fg - max_v);
            let eb = exp(bg - max_v);
            prob = ef / (ef + eb);
        }
    } else {
        prob = read_raw_mask(idx, is_f16);
    }
    prob = clamp(prob, 0.0, 1.0);

    if (do_ema && has_prev) {
        let prev = coarse_mask[idx];
        let delta = abs(prob - prev);
        let w_curr = select(select(0.55, 0.75, delta > 0.15), 0.92, delta > 0.35);
        prob = prob * w_curr + prev * (1.0 - w_curr);
    }
    coarse_mask[idx] = prob;
}

fn sample_coarse_mask(x: u32, y: u32) -> f32 {
    let fx = (f32(x) + 0.5) * (f32(params.mask_w) / f32(params.width)) - 0.5;
    let fy = (f32(y) + 0.5) * (f32(params.mask_h) / f32(params.height)) - 0.5;
    let x0 = u32(clamp(floor(fx), 0.0, f32(params.mask_w - 1u)));
    let y0 = u32(clamp(floor(fy), 0.0, f32(params.mask_h - 1u)));
    let x1 = min(x0 + 1u, params.mask_w - 1u);
    let y1 = min(y0 + 1u, params.mask_h - 1u);
    let wx = clamp(fx - f32(x0), 0.0, 1.0);
    let wy = clamp(fy - f32(y0), 0.0, 1.0);
    let m00 = coarse_mask[y0 * params.mask_w + x0];
    let m10 = coarse_mask[y0 * params.mask_w + x1];
    let m01 = coarse_mask[y1 * params.mask_w + x0];
    let m11 = coarse_mask[y1 * params.mask_w + x1];
    let top = mix(m00, m10, wx);
    let bot = mix(m01, m11, wx);
    return clamp(mix(top, bot, wy), 0.0, 1.0);
}

// Pass 1a: Separable horizontal chroma-aware RGB Joint Bilateral upsampling.
// - Fast path for pre-refined continuous alpha mattes (RVM, radius == 0): bilinearly upscales
//   directly into refined_mask (caller skips Pass 1b completely!).
// - For binary models (radius > 0): runs 1D horizontal Joint Bilateral into temporary `out_rgba`
//   (bitcast f32, unused until Pass 3), cutting 720p memory reads by >6x vs 2D 9x9!
@compute @workgroup_size(16, 16)
fn refine_mask_h(@builtin(global_invocation_id) gid: vec3<u32>) {
    let x = gid.x;
    let y = gid.y;
    if (x >= params.width || y >= params.height) {
        return;
    }
    let idx = y * params.width + x;
    let r = i32(params.radius);

    if (r == 0) {
        refined_mask[idx] = sample_coarse_mask(x, y);
        return;
    }

    let center_rgb = unpack_rgba(src_rgba[idx]);
    let inv_2_sigma_c2 = 1.0 / (2.0 * params.sigma_color * params.sigma_color);
    let sigma_s = max(f32(r) * 0.6, 1.0);
    let inv_2_sigma_s2 = 1.0 / (2.0 * sigma_s * sigma_s);

    let step = select(1, 2, r > 6);
    var sum_m = 0.0;
    var sum_w = 0.0;
    let max_x = i32(params.width) - 1;
    let row = y * params.width;

    for (var dx = -r; dx <= r; dx = dx + step) {
        let sx = u32(clamp(i32(x) + dx, 0, max_x));
        let s_rgb = unpack_rgba(src_rgba[row + sx]);
        let diff = s_rgb - center_rgb;
        let color_d2 = dot(diff, diff);
        let spatial_d2 = f32(dx * dx);
        let w = exp(-color_d2 * inv_2_sigma_c2 - spatial_d2 * inv_2_sigma_s2);
        sum_m = sum_m + sample_coarse_mask(sx, y) * w;
        sum_w = sum_w + w;
    }

    let m = clamp(sum_m / max(sum_w, 1e-5), 0.0, 1.0);
    out_rgba[idx] = bitcast<u32>(m);
}

// Pass 1b: Separable vertical chroma-aware RGB Joint Bilateral + smoothstep matte shaping.
// Only dispatched when params.radius > 0 (Fast / Balanced).
@compute @workgroup_size(16, 16)
fn refine_mask_v(@builtin(global_invocation_id) gid: vec3<u32>) {
    let x = gid.x;
    let y = gid.y;
    if (x >= params.width || y >= params.height) {
        return;
    }
    let idx = y * params.width + x;
    let r = i32(params.radius);

    let center_rgb = unpack_rgba(src_rgba[idx]);
    let inv_2_sigma_c2 = 1.0 / (2.0 * params.sigma_color * params.sigma_color);
    let sigma_s = max(f32(r) * 0.6, 1.0);
    let inv_2_sigma_s2 = 1.0 / (2.0 * sigma_s * sigma_s);

    let step = select(1, 2, r > 6);
    var sum_m = 0.0;
    var sum_w = 0.0;
    let max_y = i32(params.height) - 1;

    for (var dy = -r; dy <= r; dy = dy + step) {
        let sy = u32(clamp(i32(y) + dy, 0, max_y));
        let s_idx = sy * params.width + x;
        let s_rgb = unpack_rgba(src_rgba[s_idx]);
        let diff = s_rgb - center_rgb;
        let color_d2 = dot(diff, diff);
        let spatial_d2 = f32(dy * dy);
        let w = exp(-color_d2 * inv_2_sigma_c2 - spatial_d2 * inv_2_sigma_s2);
        sum_m = sum_m + bitcast<f32>(out_rgba[s_idx]) * w;
        sum_w = sum_w + w;
    }

    let m = clamp(sum_m / max(sum_w, 1e-5), 0.0, 1.0);
    let t = clamp((m - params.lo) / max(params.hi - params.lo, 1e-4), 0.0, 1.0);
    refined_mask[idx] = t * t * (3.0 - 2.0 * t);
}

// Pass 2a: Half-resolution horizontal mask-weighted Gaussian blur (weights each pixel by 1 - alpha
// so foreground hair/skin/clothing never bleeds outward as a halo into the blurred background).
// Running at (blur_w, blur_h) = (width/2, height/2) with half radius cuts GPU taps by 8x!
@compute @workgroup_size(16, 16)
fn masked_blur_h(@builtin(global_invocation_id) gid: vec3<u32>) {
    let hx = gid.x;
    let hy = gid.y;
    if (hx >= params.blur_w || hy >= params.blur_h) {
        return;
    }
    let r = i32(params.blur_radius);
    let max_x = i32(params.width) - 1;
    let sy = min(hy * 2u, params.height - 1u);
    let row = sy * params.width;
    let sigma = max(f32(r) * 0.55, 1.0);
    let inv_2s2 = 1.0 / (2.0 * sigma * sigma);

    var acc = vec3<f32>(0.0);
    var wsum = 0.0;
    for (var dx = -r; dx <= r; dx = dx + 1) {
        let sx = u32(clamp((i32(hx) + dx) * 2, 0, max_x));
        let idx = row + sx;
        let bg_w = clamp(1.0 - get_alpha(sx, sy), 0.005, 1.0);
        let gauss_w = exp(-f32(dx * dx) * inv_2s2);
        let w = bg_w * gauss_w;
        acc = acc + unpack_rgba(src_rgba[idx]) * w;
        wsum = wsum + w;
    }
    blur_tmp[hy * params.blur_w + hx] = vec4<f32>(acc, wsum);
}

// Pass 2b: Half-resolution vertical mask-weighted Gaussian blur -> writes normalized halo-free
// blurred background into bg_rgba[0..blur_w*blur_h].
@compute @workgroup_size(16, 16)
fn masked_blur_v(@builtin(global_invocation_id) gid: vec3<u32>) {
    let hx = gid.x;
    let hy = gid.y;
    if (hx >= params.blur_w || hy >= params.blur_h) {
        return;
    }
    let r = i32(params.blur_radius);
    let max_hy = i32(params.blur_h) - 1;
    let sigma = max(f32(r) * 0.55, 1.0);
    let inv_2s2 = 1.0 / (2.0 * sigma * sigma);

    var acc = vec3<f32>(0.0);
    var wsum = 0.0;
    for (var dy = -r; dy <= r; dy = dy + 1) {
        let sy = u32(clamp(i32(hy) + dy, 0, max_hy));
        let gauss_w = exp(-f32(dy * dy) * inv_2s2);
        let sample = blur_tmp[sy * params.blur_w + hx];
        acc = acc + sample.xyz * gauss_w;
        wsum = wsum + sample.w * gauss_w;
    }
    let rgb = acc / max(wsum, 1e-5);
    bg_rgba[hy * params.blur_w + hx] = pack_rgba(rgb);
}

fn sample_half_bg(x: u32, y: u32) -> vec3<f32> {
    let fx = (f32(x) + 0.5) * (f32(params.blur_w) / f32(params.width)) - 0.5;
    let fy = (f32(y) + 0.5) * (f32(params.blur_h) / f32(params.height)) - 0.5;
    let x0 = u32(clamp(floor(fx), 0.0, f32(params.blur_w - 1u)));
    let y0 = u32(clamp(floor(fy), 0.0, f32(params.blur_h - 1u)));
    let x1 = min(x0 + 1u, params.blur_w - 1u);
    let y1 = min(y0 + 1u, params.blur_h - 1u);
    let wx = clamp(fx - f32(x0), 0.0, 1.0);
    let wy = clamp(fy - f32(y0), 0.0, 1.0);
    let c00 = unpack_rgba(bg_rgba[y0 * params.blur_w + x0]);
    let c10 = unpack_rgba(bg_rgba[y0 * params.blur_w + x1]);
    let c01 = unpack_rgba(bg_rgba[y1 * params.blur_w + x0]);
    let c11 = unpack_rgba(bg_rgba[y1 * params.blur_w + x1]);
    return mix(mix(c00, c10, wx), mix(c01, c11, wx), wy);
}

// Pass 3: Full-resolution alpha compositing (with zero-readback RVM foreground color decontamination
// directly from tract-wgpu's NCHW F16/F32 fgr buffer, and bilinear half-res blurred BG sampling).
@compute @workgroup_size(16, 16)
fn composite(@builtin(global_invocation_id) gid: vec3<u32>) {
    let x = gid.x;
    let y = gid.y;
    if (x >= params.width || y >= params.height) {
        return;
    }
    let idx = y * params.width + x;
    let alpha = get_alpha(x, y);
    if (alpha >= 0.999 && params.has_decontam_fg == 0u) {
        out_rgba[idx] = src_rgba[idx];
        return;
    }
    let bg = select(unpack_rgba(bg_rgba[idx]), sample_half_bg(x, y), params.is_blur != 0u);
    if (alpha <= 0.001) {
        out_rgba[idx] = pack_rgba(bg);
        return;
    }
    var fg = unpack_rgba(src_rgba[idx]);
    if (params.has_decontam_fg != 0u && alpha < 0.96) {
        let fx = (f32(x) + 0.5) * (f32(params.mask_w) / f32(params.width)) - 0.5;
        let fy = (f32(y) + 0.5) * (f32(params.mask_h) / f32(params.height)) - 0.5;
        let sx = u32(clamp(round(fx), 0.0, f32(params.mask_w - 1u)));
        let sy = u32(clamp(round(fy), 0.0, f32(params.mask_h - 1u)));
        let plane = params.mask_w * params.mask_h;
        let f_idx = sy * params.mask_w + sx;
        let is_f16 = (params.flags & 1u) != 0u;
        let d_fg = vec3<f32>(
            clamp(read_raw_fgr(f_idx, is_f16), 0.0, 1.0),
            clamp(read_raw_fgr(plane + f_idx, is_f16), 0.0, 1.0),
            clamp(read_raw_fgr(2u * plane + f_idx, is_f16), 0.0, 1.0),
        );
        let edge_w = smoothstep(0.96, 0.45, alpha);
        fg = mix(fg, d_fg, edge_w);
    }
    out_rgba[idx] = pack_rgba(mix(bg, fg, alpha));
}
