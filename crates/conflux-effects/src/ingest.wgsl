// Separate lightweight shader module for GPU-direct RGBA8 -> NCHW/NHWC F16/F32 downsample
// directly into tract-wgpu's input DeviceTensor buffer (uses only 2 storage buffers).

struct IngestParams {
    width: u32,
    height: u32,
    mask_w: u32,
    mask_h: u32,
    /// Bit 0: output is F16 (else F32); Bit 4: output is NCHW (else NHWC);
    /// Bit 5: normalize RGB to [-1, 1] (`c * 2 - 1`, for PP-HumanSeg v2) else [0, 1].
    flags: u32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
}

@group(0) @binding(0) var<uniform> params: IngestParams;
@group(0) @binding(1) var<storage, read> src_rgba: array<u32>;
@group(0) @binding(2) var<storage, read_write> model_input: array<u32>;

fn unpack_rgba(p: u32) -> vec3<f32> {
    let r = f32(p & 0xFFu) * (1.0 / 255.0);
    let g = f32((p >> 8u) & 0xFFu) * (1.0 / 255.0);
    let b = f32((p >> 16u) & 0xFFu) * (1.0 / 255.0);
    return vec3<f32>(r, g, b);
}

fn sample_src_box(mx: u32, my: u32) -> vec3<f32> {
    let sx = f32(params.width) / f32(params.mask_w);
    let sy = f32(params.height) / f32(params.mask_h);
    let x0 = u32(floor(f32(mx) * sx));
    let y0 = u32(floor(f32(my) * sy));
    let x1 = min(max(u32(ceil(f32(mx + 1u) * sx)), x0 + 1u), params.width);
    let y1 = min(max(u32(ceil(f32(my + 1u) * sy)), y0 + 1u), params.height);
    let step_x = max((x1 - x0) / 3u, 1u);
    let step_y = max((y1 - y0) / 3u, 1u);
    var acc = vec3<f32>(0.0);
    var cnt = 0.0;
    for (var y = y0; y < y1; y = y + step_y) {
        let row = y * params.width;
        for (var x = x0; x < x1; x = x + step_x) {
            acc = acc + unpack_rgba(src_rgba[row + x]);
            cnt = cnt + 1.0;
        }
    }
    return acc / max(cnt, 1.0);
}

// Dispatched at ((mask_w / 2).div_ceil(16), mask_h.div_ceil(16)) so every thread writes aligned
// pairs of F16 values via pack2x16float with zero atomics (mask_w is always even: 256 or 512).
@compute @workgroup_size(16, 16)
fn ingest_rgba(@builtin(global_invocation_id) gid: vec3<u32>) {
    let px_pair = gid.x;
    let my = gid.y;
    let half_w = params.mask_w >> 1u;
    if (px_pair >= half_w || my >= params.mask_h) {
        return;
    }
    let mx0 = px_pair << 1u;
    let mx1 = mx0 + 1u;
    var c0 = sample_src_box(mx0, my);
    var c1 = sample_src_box(mx1, my);
    let is_f16 = (params.flags & 1u) != 0u;
    let is_nchw = (params.flags & 16u) != 0u;
    let norm_neg1_1 = (params.flags & 32u) != 0u;
    if (norm_neg1_1) {
        c0 = c0 * 2.0 - vec3<f32>(1.0);
        c1 = c1 * 2.0 - vec3<f32>(1.0);
    }
    let plane = params.mask_w * params.mask_h;

    if (is_nchw) {
        if (is_f16) {
            let half_plane = plane >> 1u;
            let idx = (my * params.mask_w + mx0) >> 1u;
            model_input[idx] = pack2x16float(vec2<f32>(c0.x, c1.x));
            model_input[half_plane + idx] = pack2x16float(vec2<f32>(c0.y, c1.y));
            model_input[2u * half_plane + idx] = pack2x16float(vec2<f32>(c0.z, c1.z));
        } else {
            let i0 = my * params.mask_w + mx0;
            let i1 = i0 + 1u;
            model_input[i0] = bitcast<u32>(c0.x);
            model_input[i1] = bitcast<u32>(c1.x);
            model_input[plane + i0] = bitcast<u32>(c0.y);
            model_input[plane + i1] = bitcast<u32>(c1.y);
            model_input[2u * plane + i0] = bitcast<u32>(c0.z);
            model_input[2u * plane + i1] = bitcast<u32>(c1.z);
        }
    } else {
        if (is_f16) {
            // 2 RGB pixels = 6 f16 values = 3 u32 words: (r0, g0), (b0, r1), (g1, b1)
            let w_base = (my * half_w + px_pair) * 3u;
            model_input[w_base] = pack2x16float(vec2<f32>(c0.x, c0.y));
            model_input[w_base + 1u] = pack2x16float(vec2<f32>(c0.z, c1.x));
            model_input[w_base + 2u] = pack2x16float(vec2<f32>(c1.y, c1.z));
        } else {
            let i0 = (my * params.mask_w + mx0) * 3u;
            model_input[i0] = bitcast<u32>(c0.x);
            model_input[i0 + 1u] = bitcast<u32>(c0.y);
            model_input[i0 + 2u] = bitcast<u32>(c0.z);
            model_input[i0 + 3u] = bitcast<u32>(c1.x);
            model_input[i0 + 4u] = bitcast<u32>(c1.y);
            model_input[i0 + 5u] = bitcast<u32>(c1.z);
        }
    }
}
