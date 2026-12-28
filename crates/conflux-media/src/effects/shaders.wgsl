// Conflux GPU compute shaders (WGSL / Vulkan via wgpu) for real-time webcam virtual
// background edge refinement, halo-free mask-weighted separable blur, and compositing.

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
    _pad: f32,
}

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var<storage, read> src_rgba: array<u32>;
@group(0) @binding(2) var<storage, read> coarse_mask: array<f32>;
@group(0) @binding(3) var<storage, read_write> refined_mask: array<f32>;
@group(0) @binding(4) var<storage, read_write> blur_tmp: array<vec4<f32>>;
@group(0) @binding(5) var<storage, read_write> bg_rgba: array<u32>;
@group(0) @binding(6) var<storage, read_write> out_rgba: array<u32>;
@group(0) @binding(7) var<storage, read> decontam_fg: array<u32>;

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

// Pass 1: Chroma-aware full-RGB Joint Bilateral Upsampling + smoothstep matte shaping.
// Uses full 3-channel RGB color similarity (so sunlit skin vs equally bright wall preserves
// distinct warm/cool chroma edges!) while snapping the coarse mask cleanly onto camera contours.
@compute @workgroup_size(16, 16)
fn refine_mask(@builtin(global_invocation_id) gid: vec3<u32>) {
    let x = gid.x;
    let y = gid.y;
    if (x >= params.width || y >= params.height) {
        return;
    }
    let idx = y * params.width + x;
    let center_rgb = unpack_rgba(src_rgba[idx]);
    let r = i32(params.radius);

    // Fast path for pre-refined continuous alpha mattes (e.g. RVM MobileNetV3):
    // when radius == 0, bilinearly upscale directly without altering RVM's fine alpha matte.
    if (r == 0) {
        refined_mask[idx] = sample_coarse_mask(x, y);
        return;
    }

    let inv_2_sigma_c2 = 1.0 / (2.0 * params.sigma_color * params.sigma_color);
    let sigma_s = max(f32(r) * 0.6, 1.0);
    let inv_2_sigma_s2 = 1.0 / (2.0 * sigma_s * sigma_s);

    // Stride 2 for larger radii keeps the 2D tap count bounded (~25–49 taps) at 1080p.
    let step = select(1, 2, r > 4);
    var sum_m = 0.0;
    var sum_w = 0.0;
    let max_x = i32(params.width) - 1;
    let max_y = i32(params.height) - 1;

    for (var dy = -r; dy <= r; dy = dy + step) {
        let sy = u32(clamp(i32(y) + dy, 0, max_y));
        for (var dx = -r; dx <= r; dx = dx + step) {
            let sx = u32(clamp(i32(x) + dx, 0, max_x));
            let s_rgb = unpack_rgba(src_rgba[sy * params.width + sx]);
            let diff = s_rgb - center_rgb;
            // Weight chroma differences strongly alongside luminance
            let color_d2 = dot(diff, diff);
            let spatial_d2 = f32(dx * dx + dy * dy);
            let w = exp(-color_d2 * inv_2_sigma_c2 - spatial_d2 * inv_2_sigma_s2);
            sum_m = sum_m + sample_coarse_mask(sx, sy) * w;
            sum_w = sum_w + w;
        }
    }

    let m = clamp(sum_m / max(sum_w, 1e-5), 0.0, 1.0);
    let t = clamp((m - params.lo) / max(params.hi - params.lo, 1e-4), 0.0, 1.0);
    refined_mask[idx] = t * t * (3.0 - 2.0 * t);
}

// Pass 2a: Horizontal mask-weighted Gaussian-approximating blur (weights each pixel by 1 - alpha
// so foreground hair/skin/clothing never bleeds outward as a halo into the blurred background).
@compute @workgroup_size(16, 16)
fn masked_blur_h(@builtin(global_invocation_id) gid: vec3<u32>) {
    let x = gid.x;
    let y = gid.y;
    if (x >= params.width || y >= params.height) {
        return;
    }
    let r = i32(params.blur_radius);
    let max_x = i32(params.width) - 1;
    let row = y * params.width;
    let step = select(1, 2, r > 14);
    let sigma = max(f32(r) * 0.55, 1.0);
    let inv_2s2 = 1.0 / (2.0 * sigma * sigma);

    var acc = vec3<f32>(0.0);
    var wsum = 0.0;
    for (var dx = -r; dx <= r; dx = dx + step) {
        let sx = u32(clamp(i32(x) + dx, 0, max_x));
        let idx = row + sx;
        let bg_w = clamp(1.0 - refined_mask[idx], 0.005, 1.0);
        let gauss_w = exp(-f32(dx * dx) * inv_2s2);
        let w = bg_w * gauss_w;
        acc = acc + unpack_rgba(src_rgba[idx]) * w;
        wsum = wsum + w;
    }
    blur_tmp[row + x] = vec4<f32>(acc, wsum);
}

// Pass 2b: Vertical mask-weighted Gaussian blur -> writes normalized halo-free blurred BG into bg_rgba.
@compute @workgroup_size(16, 16)
fn masked_blur_v(@builtin(global_invocation_id) gid: vec3<u32>) {
    let x = gid.x;
    let y = gid.y;
    if (x >= params.width || y >= params.height) {
        return;
    }
    let r = i32(params.blur_radius);
    let max_y = i32(params.height) - 1;
    let step = select(1, 2, r > 14);
    let sigma = max(f32(r) * 0.55, 1.0);
    let inv_2s2 = 1.0 / (2.0 * sigma * sigma);

    var acc = vec3<f32>(0.0);
    var wsum = 0.0;
    for (var dy = -r; dy <= r; dy = dy + step) {
        let sy = u32(clamp(i32(y) + dy, 0, max_y));
        let gauss_w = exp(-f32(dy * dy) * inv_2s2);
        let sample = blur_tmp[sy * params.width + x];
        acc = acc + sample.xyz * gauss_w;
        wsum = wsum + sample.w * gauss_w;
    }
    let rgb = acc / max(wsum, 1e-5);
    bg_rgba[y * params.width + x] = pack_rgba(rgb);
}

// Pass 3: Final alpha compositing (with optional RVM foreground color decontamination near edges).
@compute @workgroup_size(16, 16)
fn composite(@builtin(global_invocation_id) gid: vec3<u32>) {
    let x = gid.x;
    let y = gid.y;
    if (x >= params.width || y >= params.height) {
        return;
    }
    let idx = y * params.width + x;
    let alpha = refined_mask[idx];
    if (alpha >= 0.999 && params.has_decontam_fg == 0u) {
        out_rgba[idx] = src_rgba[idx];
        return;
    }
    if (alpha <= 0.001) {
        out_rgba[idx] = bg_rgba[idx];
        return;
    }
    var fg = unpack_rgba(src_rgba[idx]);
    if (params.has_decontam_fg != 0u && alpha < 0.96) {
        // Blend RVM's decontaminated foreground RGB near semi-transparent hair/edge pixels
        // while keeping full-resolution sharp camera RGB in solid interior regions.
        let fx = (f32(x) + 0.5) * (f32(params.mask_w) / f32(params.width)) - 0.5;
        let fy = (f32(y) + 0.5) * (f32(params.mask_h) / f32(params.height)) - 0.5;
        let sx = u32(clamp(round(fx), 0.0, f32(params.mask_w - 1u)));
        let sy = u32(clamp(round(fy), 0.0, f32(params.mask_h - 1u)));
        let d_fg = unpack_rgba(decontam_fg[sy * params.mask_w + sx]);
        let edge_w = smoothstep(0.96, 0.45, alpha);
        fg = mix(fg, d_fg, edge_w);
    }
    let bg = unpack_rgba(bg_rgba[idx]);
    out_rgba[idx] = pack_rgba(mix(bg, fg, alpha));
}
