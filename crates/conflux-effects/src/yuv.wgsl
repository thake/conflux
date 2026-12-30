// GPU-native BT.601 limited-range I420 <-> RGBA8 conversion shaders (only 2 storage buffers).
// Eliminates both CPU GStreamer `videoconvert` stages AND cuts GPU upload + readback bandwidth
// by 2.67x (1.38 MB vs 3.68 MB at 720p) with zero byte atomics.

struct YuvParams {
    width: u32,
    height: u32,
    _pad0: u32,
    _pad1: u32,
}

@group(0) @binding(0) var<uniform> params: YuvParams;
@group(0) @binding(1) var<storage, read> src_buf: array<u32>;
@group(0) @binding(2) var<storage, read_write> dst_buf: array<u32>;

fn read_src_u8(byte_idx: u32) -> f32 {
    let word = src_buf[byte_idx >> 2u];
    let shift = (byte_idx & 3u) * 8u;
    return f32((word >> shift) & 0xFFu);
}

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

fn rgb_to_y_u8(rgb: vec3<f32>) -> u32 {
    let y = 16.0 + 219.0 * (0.299 * rgb.x + 0.587 * rgb.y + 0.114 * rgb.z);
    return u32(clamp(y + 0.5, 16.0, 235.0));
}

fn rgb_to_u_u8(rgb: vec3<f32>) -> u32 {
    let u = 128.0 + 224.0 * (-0.168736 * rgb.x - 0.331264 * rgb.y + 0.5 * rgb.z);
    return u32(clamp(u + 0.5, 16.0, 240.0));
}

fn rgb_to_v_u8(rgb: vec3<f32>) -> u32 {
    let v = 128.0 + 224.0 * (0.5 * rgb.x - 0.418688 * rgb.y - 0.081312 * rgb.z);
    return u32(clamp(v + 0.5, 16.0, 240.0));
}

// Pass A: Tight-packed I420 (src_buf) -> RGBA8 (dst_buf). Dispatched at (width, height).
@compute @workgroup_size(16, 16)
fn i420_to_rgba(@builtin(global_invocation_id) gid: vec3<u32>) {
    let x = gid.x;
    let y = gid.y;
    if (x >= params.width || y >= params.height) {
        return;
    }
    let y_plane = params.width * params.height;
    let half_w = params.width >> 1u;
    let uv_plane = half_w * (params.height >> 1u);
    let uv_idx = (y >> 1u) * half_w + (x >> 1u);

    let y_val = (read_src_u8(y * params.width + x) - 16.0) * (1.0 / 219.0);
    let u_val = (read_src_u8(y_plane + uv_idx) - 128.0) * (1.0 / 224.0);
    let v_val = (read_src_u8(y_plane + uv_plane + uv_idx) - 128.0) * (1.0 / 224.0);

    let r = clamp(y_val + 1.402 * v_val, 0.0, 1.0);
    let g = clamp(y_val - 0.344136 * u_val - 0.714136 * v_val, 0.0, 1.0);
    let b = clamp(y_val + 1.772 * u_val, 0.0, 1.0);
    dst_buf[y * params.width + x] = pack_rgba(vec3<f32>(r, g, b));
}

// Pass B1: RGBA8 (src_buf) -> I420 Y plane (dst_buf). Dispatched at (width/4, height).
@compute @workgroup_size(16, 16)
fn rgba_to_i420_y(@builtin(global_invocation_id) gid: vec3<u32>) {
    let x4 = gid.x;
    let y = gid.y;
    let w4 = params.width >> 2u;
    if (x4 >= w4 || y >= params.height) {
        return;
    }
    let base = y * params.width + (x4 << 2u);
    let y0 = rgb_to_y_u8(unpack_rgba(src_buf[base]));
    let y1 = rgb_to_y_u8(unpack_rgba(src_buf[base + 1u]));
    let y2 = rgb_to_y_u8(unpack_rgba(src_buf[base + 2u]));
    let y3 = rgb_to_y_u8(unpack_rgba(src_buf[base + 3u]));
    dst_buf[y * w4 + x4] = y0 | (y1 << 8u) | (y2 << 16u) | (y3 << 24u);
}

fn avg_2x2_rgb(x: u32, y: u32) -> vec3<f32> {
    let r0 = y * params.width + x;
    let r1 = (y + 1u) * params.width + x;
    return (unpack_rgba(src_buf[r0]) + unpack_rgba(src_buf[r0 + 1u])
        + unpack_rgba(src_buf[r1]) + unpack_rgba(src_buf[r1 + 1u])) * 0.25;
}

// Pass B2: RGBA8 (src_buf) -> I420 U & V planes (dst_buf). Dispatched at (width/8, height/2).
@compute @workgroup_size(16, 16)
fn rgba_to_i420_uv(@builtin(global_invocation_id) gid: vec3<u32>) {
    let cx4 = gid.x;
    let cy = gid.y;
    let cw4 = params.width >> 3u;
    let ch = params.height >> 1u;
    if (cx4 >= cw4 || cy >= ch) {
        return;
    }
    let y_words = (params.width * params.height) >> 2u;
    let uv_words = cw4 * ch;
    let px = cx4 << 3u;
    let py = cy << 1u;

    let c0 = avg_2x2_rgb(px, py);
    let c1 = avg_2x2_rgb(px + 2u, py);
    let c2 = avg_2x2_rgb(px + 4u, py);
    let c3 = avg_2x2_rgb(px + 6u, py);

    let u_word = rgb_to_u_u8(c0)
        | (rgb_to_u_u8(c1) << 8u)
        | (rgb_to_u_u8(c2) << 16u)
        | (rgb_to_u_u8(c3) << 24u);
    let v_word = rgb_to_v_u8(c0)
        | (rgb_to_v_u8(c1) << 8u)
        | (rgb_to_v_u8(c2) << 16u)
        | (rgb_to_v_u8(c3) << 24u);
    let off = cy * cw4 + cx4;
    dst_buf[y_words + off] = u_word;
    dst_buf[y_words + uv_words + off] = v_word;
}
