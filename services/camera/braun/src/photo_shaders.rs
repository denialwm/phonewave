//! WGSL compute shaders for braun's Vulkan still-photo ISP.
//!
//! Every shader targets standard WGSL 1.0 -> SPIR-V 1.3 (Vulkan 1.1 core,
//! zero optional device extensions) and stays within 5 storage buffers + 1
//! uniform buffer per pass so it runs cleanly across Adreno, Mali/PanVK,
//! and desktop GPUs.

pub(super) const UNPACK_GUIDE_WGSL: &str = r#"
struct Params {
    // [width, height, stride, is_mtk]
    dims: vec4<u32>,
    // Bayer cell offsets [R, G1, G2, B]
    cell_dx: vec4<u32>,
    cell_dy: vec4<u32>,
    // [black, inv_exp_1e4, clip, 0]
    levels: vec4<f32>,
}

@group(0) @binding(0) var<storage, read> raw_words: array<u32>;
@group(0) @binding(1) var<storage, read_write> bayer_out: array<f32>;
@group(0) @binding(2) var<storage, read_write> pyr0_out: array<f32>;
@group(0) @binding(3) var<storage, read_write> peak_out: array<f32>;
@group(0) @binding(4) var<uniform> p: Params;

fn read_byte(off: u32) -> u32 {
    return (raw_words[off >> 2u] >> ((off & 3u) * 8u)) & 0xffu;
}

fn read_qcom_pair(row_off: u32, x0: u32) -> vec2<f32> {
    let group = row_off + (x0 >> 2u) * 5u;
    let sub = x0 & 3u;
    let lsb = read_byte(group + 4u);
    let hi0 = read_byte(group + sub);
    let hi1 = read_byte(group + sub + 1u);
    let lo0 = (lsb >> (sub * 2u)) & 3u;
    let lo1 = (lsb >> ((sub + 1u) * 2u)) & 3u;
    return vec2<f32>(f32((hi0 << 2u) | lo0), f32((hi1 << 2u) | lo1));
}

fn pick4(p00: f32, p10: f32, p01: f32, p11: f32, dx: u32, dy: u32) -> f32 {
    let top = select(p00, p10, dx != 0u);
    let bot = select(p01, p11, dx != 0u);
    return select(top, bot, dy != 0u);
}

@compute @workgroup_size(16, 16, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let width = p.dims.x;
    let height = p.dims.y;
    let cells_x = width >> 1u;
    let cells_y = height >> 1u;
    let cx = gid.x;
    let cy = gid.y;
    if cx >= cells_x || cy >= cells_y {
        return;
    }

    let stride = p.dims.z;
    let is_mtk = p.dims.w != 0u;
    let x0 = cx * 2u;
    let y0 = cy * 2u;
    let row0 = y0 * stride;
    let row1 = (y0 + 1u) * stride;

    var s00: f32;
    var s10: f32;
    var s01: f32;
    var s11: f32;
    if is_mtk {
        let w0 = raw_words[(row0 + x0 * 2u) >> 2u];
        let w1 = raw_words[(row1 + x0 * 2u) >> 2u];
        s00 = f32(min((w0 & 0xffffu) >> 4u, 1023u));
        s10 = f32(min(w0 >> 20u, 1023u));
        s01 = f32(min((w1 & 0xffffu) >> 4u, 1023u));
        s11 = f32(min(w1 >> 20u, 1023u));
    } else {
        let top = read_qcom_pair(row0, x0);
        let bot = read_qcom_pair(row1, x0);
        s00 = top.x;
        s10 = top.y;
        s01 = bot.x;
        s11 = bot.y;
    }

    let black = p.levels.x;
    let r0 = y0 * width;
    let r1 = (y0 + 1u) * width;
    bayer_out[r0 + x0] = s00 - black;
    bayer_out[r0 + x0 + 1u] = s10 - black;
    bayer_out[r1 + x0] = s01 - black;
    bayer_out[r1 + x0 + 1u] = s11 - black;

    let g1 = pick4(s00, s10, s01, s11, p.cell_dx.y, p.cell_dy.y);
    let g2 = pick4(s00, s10, s01, s11, p.cell_dx.z, p.cell_dy.z);
    let g_val = max((g1 + g2) * 0.5 - black, 0.0);
    let cell_idx = cy * cells_x + cx;
    pyr0_out[cell_idx] = log(1.0 + g_val * p.levels.y);
    peak_out[cell_idx] = max(max(s00, s10), max(s01, s11));
}
"#;

pub(super) const DOWNSAMPLE_WGSL: &str = r#"
struct Params {
    // [src_w, src_h, dst_w, dst_h]
    dims: vec4<u32>,
}

@group(0) @binding(0) var<storage, read> src: array<f32>;
@group(0) @binding(1) var<storage, read_write> dst: array<f32>;
@group(0) @binding(2) var<uniform> p: Params;

@compute @workgroup_size(16, 16, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dst_w = p.dims.z;
    let dst_h = p.dims.w;
    if gid.x >= dst_w || gid.y >= dst_h {
        return;
    }
    let src_w = p.dims.x;
    let src_h = p.dims.y;
    let x0 = min(gid.x * 2u, src_w - 1u);
    let x1 = min(x0 + 1u, src_w - 1u);
    let y0 = min(gid.y * 2u, src_h - 1u);
    let y1 = min(y0 + 1u, src_h - 1u);
    let v = 0.25 * (
        src[y0 * src_w + x0] +
        src[y0 * src_w + x1] +
        src[y1 * src_w + x0] +
        src[y1 * src_w + x1]
    );
    dst[gid.y * dst_w + gid.x] = v;
}
"#;

pub(super) const TILE_ALIGN_WGSL: &str = r#"
struct Params {
    // [w0, h0, w1, h1]
    dims: vec4<u32>,
    // [tiles_x, tiles_y, gdx_i32, gdy_i32]
    grid: vec4<i32>,
    // [ref_clip_guide, 0, 0, 0]
    cfg: vec4<f32>,
}

@group(0) @binding(0) var<storage, read> ref_p0: array<f32>;
@group(0) @binding(1) var<storage, read> cur_p0: array<f32>;
@group(0) @binding(2) var<storage, read> ref_p1: array<f32>;
@group(0) @binding(3) var<storage, read> cur_p1: array<f32>;
@group(0) @binding(4) var<storage, read_write> shifts: array<vec2<f32>>;
@group(0) @binding(5) var<uniform> p: Params;

const TILE: u32 = 16u;

var<workgroup> ref_s: array<f32, 256>;
var<workgroup> cur_s: array<f32, 400>;
var<workgroup> red_s: array<f32, 64>;
var<workgroup> best1_s: vec2<i32>;

// One 64-thread workgroup processes one 16x16-cell tile cooperatively in shared
// memory, achieving coalesced global reads and evaluating all 25 search offsets
// in parallel per pyramid level.
@compute @workgroup_size(8, 8, 1)
fn main(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
    @builtin(local_invocation_index) tid: u32,
) {
    let tiles_x = u32(p.grid.x);
    let tiles_y = u32(p.grid.y);
    let tx = wid.x;
    let ty = wid.y;
    if tx >= tiles_x || ty >= tiles_y {
        return;
    }
    let gdx = p.grid.z;
    let gdy = p.grid.w;
    let w0 = p.dims.x;
    let h0 = p.dims.y;
    let w1 = p.dims.z;
    let h1 = p.dims.w;
    if w0 < TILE * 2u || h0 < TILE * 2u {
        if tid == 0u {
            shifts[ty * tiles_x + tx] = vec2<f32>(f32(gdx), f32(gdy));
        }
        return;
    }

    let x0 = tx * TILE;
    let y0 = ty * TILE;
    let x1 = min(x0 + TILE, w0);
    let y1 = min(y0 + TILE, h0);
    let tw = x1 - x0;
    let th = y1 - y0;
    let cnt0 = max(f32(tw * th), 1.0);

    let hx0 = min(x0 >> 1u, w1 - 1u);
    let hy0 = min(y0 >> 1u, h1 - 1u);
    let hx1 = max(min((x1 + 1u) >> 1u, w1), hx0 + 1u);
    let hy1 = max(min((y1 + 1u) >> 1u, h1), hy0 + 1u);
    let htw = hx1 - hx0;
    let hth = hy1 - hy0;
    let hcnt = max(f32(htw * hth), 1.0);

    let g1x = gdx / 2;
    let g1y = gdy / 2;
    let w1_max = i32(w1) - 1;
    let h1_max = i32(h1) - 1;

    // --- Level 1 (half-res 8x8 tile, 12x12 cur patch) ---
    var r1_val = 0.0;
    if lid.x < htw && lid.y < hth {
        r1_val = ref_p1[(hy0 + lid.y) * w1 + (hx0 + lid.x)];
        ref_s[lid.y * 8u + lid.x] = r1_val;
    }
    red_s[tid] = r1_val;
    for (var i = tid; i < 144u; i = i + 64u) {
        let px = i % 12u;
        let py = i / 12u;
        let bx = u32(clamp(i32(hx0) + g1x - 2 + i32(px), 0, w1_max));
        let by = u32(clamp(i32(hy0) + g1y - 2 + i32(py), 0, h1_max));
        cur_s[i] = cur_p1[by * w1 + bx];
    }
    workgroupBarrier();

    for (var s = 32u; s > 0u; s = s >> 1u) {
        if tid < s {
            red_s[tid] = red_s[tid] + red_s[tid + s];
        }
        workgroupBarrier();
    }
    let sum_a1 = red_s[0u];
    workgroupBarrier();

    var cand_c1 = 1e30;
    if tid < 25u {
        let ox = i32(tid % 5u) - 2;
        let oy = i32(tid / 5u) - 2;
        let ux = u32(ox + 2);
        let uy = u32(oy + 2);
        var sum_b = 0.0;
        for (var y = 0u; y < hth; y = y + 1u) {
            let crow = (y + uy) * 12u + ux;
            for (var x = 0u; x < htw; x = x + 1u) {
                sum_b = sum_b + cur_s[crow + x];
            }
        }
        let dm = (sum_a1 - sum_b) / hcnt;
        var sad = 0.0;
        for (var y = 0u; y < hth; y = y + 1u) {
            let rrow = y * 8u;
            let crow = (y + uy) * 12u + ux;
            for (var x = 0u; x < htw; x = x + 1u) {
                sad = sad + abs(ref_s[rrow + x] - cur_s[crow + x] - dm);
            }
        }
        let d2 = f32(ox * ox + oy * oy);
        cand_c1 = (sad / hcnt) * (1.0 + 0.005 * d2) + 1e-4 * d2;
    }
    red_s[tid] = cand_c1;
    workgroupBarrier();

    if tid == 0u {
        var best_c = 1e30;
        var best_ox = 0;
        var best_oy = 0;
        for (var k = 0u; k < 25u; k = k + 1u) {
            let c = red_s[k];
            if c < best_c {
                best_c = c;
                best_ox = i32(k % 5u) - 2;
                best_oy = i32(k / 5u) - 2;
            }
        }
        best1_s = vec2<i32>(g1x + best_ox, g1y + best_oy);
    }
    workgroupBarrier();

    // --- Level 0 (full-res 16x16 tile): load ref + global-shift cur ---
    let w0_max = i32(w0) - 1;
    let h0_max = i32(h0) - 1;
    let ref_clip_guide = p.cfg.x;
    var part_a = 0.0;
    var part_bg = 0.0;
    var part_min = 1e30;
    var part_max = -1e30;
    var part_clip = 0.0;
    for (var i = tid; i < 256u; i = i + 64u) {
        let px = i & 15u;
        let py = i >> 4u;
        if px < tw && py < th {
            let ra = ref_p0[(y0 + py) * w0 + (x0 + px)];
            let gx = u32(clamp(i32(x0 + px) + gdx, 0, w0_max));
            let gy = u32(clamp(i32(y0 + py) + gdy, 0, h0_max));
            let bg = cur_p0[gy * w0 + gx];
            ref_s[i] = ra;
            cur_s[i] = bg;
            part_a = part_a + ra;
            part_bg = part_bg + bg;
            part_min = min(part_min, ra);
            part_max = max(part_max, ra);
            if ra >= ref_clip_guide {
                part_clip = part_clip + 1.0;
            }
        }
    }
    red_s[tid] = part_min;
    workgroupBarrier();
    for (var s = 32u; s > 0u; s = s >> 1u) {
        if tid < s {
            red_s[tid] = min(red_s[tid], red_s[tid + s]);
        }
        workgroupBarrier();
    }
    let min_a0 = red_s[0u];
    workgroupBarrier();

    red_s[tid] = part_max;
    workgroupBarrier();
    for (var s = 32u; s > 0u; s = s >> 1u) {
        if tid < s {
            red_s[tid] = max(red_s[tid], red_s[tid + s]);
        }
        workgroupBarrier();
    }
    let max_a0 = red_s[0u];
    workgroupBarrier();

    red_s[tid] = part_clip;
    workgroupBarrier();
    for (var s = 32u; s > 0u; s = s >> 1u) {
        if tid < s {
            red_s[tid] = red_s[tid] + red_s[tid + s];
        }
        workgroupBarrier();
    }
    let clip_cnt0 = red_s[0u];
    let tile_invalid = (max_a0 - min_a0 < 0.04) || (clip_cnt0 * 4.0 >= cnt0);
    workgroupBarrier();

    red_s[tid] = part_a;
    workgroupBarrier();
    for (var s = 32u; s > 0u; s = s >> 1u) {
        if tid < s {
            red_s[tid] = red_s[tid] + red_s[tid + s];
        }
        workgroupBarrier();
    }
    let sum_a0 = red_s[0u];
    workgroupBarrier();

    red_s[tid] = part_bg;
    workgroupBarrier();
    for (var s = 32u; s > 0u; s = s >> 1u) {
        if tid < s {
            red_s[tid] = red_s[tid] + red_s[tid + s];
        }
        workgroupBarrier();
    }
    let dm_g = (sum_a0 - red_s[0u]) / cnt0;
    workgroupBarrier();

    var part_sad_g = 0.0;
    for (var i = tid; i < 256u; i = i + 64u) {
        let px = i & 15u;
        let py = i >> 4u;
        if px < tw && py < th {
            part_sad_g = part_sad_g + abs(ref_s[i] - cur_s[i] - dm_g);
        }
    }
    red_s[tid] = part_sad_g;
    workgroupBarrier();
    for (var s = 32u; s > 0u; s = s >> 1u) {
        if tid < s {
            red_s[tid] = red_s[tid] + red_s[tid + s];
        }
        workgroupBarrier();
    }
    let global_sad = red_s[0u] / cnt0;

    // Load 20x20 Level-0 cur patch around best1 * 2.
    let base_x = best1_s.x * 2;
    let base_y = best1_s.y * 2;
    for (var i = tid; i < 400u; i = i + 64u) {
        let px = i % 20u;
        let py = i / 20u;
        let bx = u32(clamp(i32(x0) + base_x - 2 + i32(px), 0, w0_max));
        let by = u32(clamp(i32(y0) + base_y - 2 + i32(py), 0, h0_max));
        cur_s[i] = cur_p0[by * w0 + bx];
    }
    workgroupBarrier();

    var cand_c0 = 1e30;
    if !tile_invalid && tid < 25u {
        let ox = i32(tid % 5u) - 2;
        let oy = i32(tid / 5u) - 2;
        let cx = base_x + ox;
        let cy = base_y + oy;
        let ddx = cx - gdx;
        let ddy = cy - gdy;
        if abs(ddx) <= 8 && abs(ddy) <= 8 {
            let ux = u32(ox + 2);
            let uy = u32(oy + 2);
            var sum_b = 0.0;
            for (var y = 0u; y < th; y = y + 1u) {
                let crow = (y + uy) * 20u + ux;
                for (var x = 0u; x < tw; x = x + 1u) {
                    sum_b = sum_b + cur_s[crow + x];
                }
            }
            let dm = (sum_a0 - sum_b) / cnt0;
            var sad = 0.0;
            for (var y = 0u; y < th; y = y + 1u) {
                let rrow = y * 16u;
                let crow = (y + uy) * 20u + ux;
                for (var x = 0u; x < tw; x = x + 1u) {
                    sad = sad + abs(ref_s[rrow + x] - cur_s[crow + x] - dm);
                }
            }
            let d2 = f32(ddx * ddx + ddy * ddy);
            cand_c0 = (sad / cnt0) * (1.0 + 0.0015 * d2) + 2e-5 * d2;
        }
    }
    red_s[tid] = cand_c0;
    workgroupBarrier();

    if tid == 0u {
        var best_c = global_sad;
        var best_x = gdx;
        var best_y = gdy;
        for (var k = 0u; k < 25u; k = k + 1u) {
            let c = red_s[k];
            if c < best_c {
                best_c = c;
                best_x = base_x + (i32(k % 5u) - 2);
                best_y = base_y + (i32(k / 5u) - 2);
            }
        }
        let use_local = !tile_invalid && best_c < global_sad * 0.92;
        let win_x = select(gdx, best_x, use_local);
        let win_y = select(gdy, best_y, use_local);
        var sub_x = 0.0;
        var sub_y = 0.0;
        let ox = win_x - base_x;
        let oy = win_y - base_y;
        if !tile_invalid && ox >= -1 && ox <= 1 && oy >= -1 && oy <= 1 {
            let idx = u32((oy + 2) * 5 + (ox + 2));
            let c0 = red_s[idx];
            let cl = red_s[idx - 1u];
            let cr = red_s[idx + 1u];
            let cu = red_s[idx - 5u];
            let cd = red_s[idx + 5u];
            if c0 < 1e20 && cl < 1e20 && cr < 1e20 {
                let denom = cl + cr - 2.0 * c0;
                if denom > 1e-6 {
                    sub_x = clamp(0.5 * (cl - cr) / denom, -0.48, 0.48);
                }
            }
            if c0 < 1e20 && cu < 1e20 && cd < 1e20 {
                let denom = cu + cd - 2.0 * c0;
                if denom > 1e-6 {
                    sub_y = clamp(0.5 * (cu - cd) / denom, -0.48, 0.48);
                }
            }
        }
        shifts[ty * tiles_x + tx] = vec2<f32>(f32(win_x) + sub_x, f32(win_y) + sub_y);
    }
}
"#;

pub(super) const TILE_MEDIAN_WGSL: &str = r#"
struct Params {
    // [tiles_x, tiles_y, 0, 0]
    dims: vec4<u32>,
}

@group(0) @binding(0) var<storage, read> shifts_in: array<vec2<f32>>;
@group(0) @binding(1) var<storage, read_write> shifts_out: array<vec2<f32>>;
@group(0) @binding(2) var<uniform> p: Params;

@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = p.dims.x;
    let h = p.dims.y;
    if gid.x >= w || gid.y >= h {
        return;
    }
    let idx = gid.y * w + gid.x;
    if w < 3u || h < 3u {
        shifts_out[idx] = shifts_in[idx];
        return;
    }
    let w_max = i32(w) - 1;
    let h_max = i32(h) - 1;
    var xs: array<f32, 9>;
    var ys: array<f32, 9>;
    var k = 0u;
    for (var dy = -1; dy <= 1; dy = dy + 1) {
        let ny = u32(clamp(i32(gid.y) + dy, 0, h_max));
        let row = ny * w;
        for (var dx = -1; dx <= 1; dx = dx + 1) {
            let nx = u32(clamp(i32(gid.x) + dx, 0, w_max));
            let s = shifts_in[row + nx];
            xs[k] = s.x;
            ys[k] = s.y;
            k = k + 1u;
        }
    }
    for (var i = 1u; i < 9u; i = i + 1u) {
        let vx = xs[i];
        var j = i;
        while j > 0u && xs[j - 1u] > vx {
            xs[j] = xs[j - 1u];
            j = j - 1u;
        }
        xs[j] = vx;
        let vy = ys[i];
        var m = i;
        while m > 0u && ys[m - 1u] > vy {
            ys[m] = ys[m - 1u];
            m = m - 1u;
        }
        ys[m] = vy;
    }
    shifts_out[idx] = vec2<f32>(xs[4], ys[4]);
}
"#;

pub(super) const WARP_FRAME_WGSL: &str = r#"
struct Params {
    // [width, height, tiles_x, tiles_y]
    dims: vec4<u32>,
    // [clip, clip_taper, uniform_zero, 0]
    cfg: vec4<f32>,
}

@group(0) @binding(0) var<storage, read> src_bayer: array<f32>;
@group(0) @binding(1) var<storage, read> src_peak: array<f32>;
@group(0) @binding(2) var<storage, read> shifts: array<vec2<f32>>;
@group(0) @binding(3) var<storage, read_write> dst_bayer: array<f32>;
@group(0) @binding(4) var<storage, read_write> dst_cw: array<f32>;
@group(0) @binding(5) var<uniform> p: Params;

fn fold_i(idx: i32, length: i32) -> u32 {
    var f = idx;
    if f < 0 {
        f = f + 2 * ((1 - f) / 2);
    } else if f >= length {
        f = f - 2 * ((f - length) / 2 + 1);
    }
    return u32(clamp(f, 0, length - 1));
}

// Clip weight of a cell that lies outside the sensor. It holds no data, which
// is not the same as a clipped cell's 0.
const NO_DATA: f32 = -1.0;

fn clip_weight(peak: f32, clip: f32, taper: f32) -> f32 {
    let t = clamp((clip - peak) / taper, 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

fn catmull_weights(t: f32) -> vec4<f32> {
    let t2 = t * t;
    let t3 = t2 * t;
    return vec4<f32>(
        -0.5 * t + t2 - 0.5 * t3,
        1.0 - 2.5 * t2 + 1.5 * t3,
        0.5 * t + 2.0 * t2 - 1.5 * t3,
        -0.5 * t2 + 0.5 * t3,
    );
}

fn sample_catmull_phase(
    xs: vec4<u32>,
    ys: vec4<u32>,
    wx: vec4<f32>,
    wy: vec4<f32>,
    sub_x: u32,
    sub_y: u32,
    width: u32,
) -> f32 {
    let r0 = (ys.x + sub_y) * width;
    let r1 = (ys.y + sub_y) * width;
    let r2 = (ys.z + sub_y) * width;
    let r3 = (ys.w + sub_y) * width;
    let x0 = xs.x + sub_x;
    let x1 = xs.y + sub_x;
    let x2 = xs.z + sub_x;
    let x3 = xs.w + sub_x;

    let v00 = src_bayer[r0 + x0]; let v10 = src_bayer[r0 + x1]; let v20 = src_bayer[r0 + x2]; let v30 = src_bayer[r0 + x3];
    let v01 = src_bayer[r1 + x0]; let v11 = src_bayer[r1 + x1]; let v21 = src_bayer[r1 + x2]; let v31 = src_bayer[r1 + x3];
    let v02 = src_bayer[r2 + x0]; let v12 = src_bayer[r2 + x1]; let v22 = src_bayer[r2 + x2]; let v32 = src_bayer[r2 + x3];
    let v03 = src_bayer[r3 + x0]; let v13 = src_bayer[r3 + x1]; let v23 = src_bayer[r3 + x2]; let v33 = src_bayer[r3 + x3];

    let row0 = v00 * wx.x + v10 * wx.y + v20 * wx.z + v30 * wx.w;
    let row1 = v01 * wx.x + v11 * wx.y + v21 * wx.z + v31 * wx.w;
    let row2 = v02 * wx.x + v12 * wx.y + v22 * wx.z + v32 * wx.w;
    let row3 = v03 * wx.x + v13 * wx.y + v23 * wx.z + v33 * wx.w;
    let val = row0 * wy.x + row1 * wy.y + row2 * wy.z + row3 * wy.w;
    let lo = min(min(v11, v21), min(v12, v22));
    let hi = max(max(v11, v21), max(v12, v22));
    return clamp(val, lo, hi);
}

@compute @workgroup_size(16, 16, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let width = p.dims.x;
    let height = p.dims.y;
    let cells_x = width >> 1u;
    let cells_y = height >> 1u;
    let cx = gid.x;
    let cy = gid.y;
    if cx >= cells_x || cy >= cells_y {
        return;
    }

    var sf = vec2<f32>(0.0, 0.0);
    if p.cfg.z < 0.5 {
        let tx_n = p.dims.z;
        let ty_n = p.dims.w;
        let u = clamp((f32(cx) + 0.5) * (1.0 / 16.0) - 0.5, 0.0, f32(tx_n - 1u));
        let v = clamp((f32(cy) + 0.5) * (1.0 / 16.0) - 0.5, 0.0, f32(ty_n - 1u));
        let x0 = min(u32(u), tx_n - 1u);
        let x1 = min(x0 + 1u, tx_n - 1u);
        let y0 = min(u32(v), ty_n - 1u);
        let y1 = min(y0 + 1u, ty_n - 1u);
        let fx = u - f32(x0);
        let fy = v - f32(y0);
        let s00 = shifts[y0 * tx_n + x0];
        let s10 = shifts[y0 * tx_n + x1];
        let s01 = shifts[y1 * tx_n + x0];
        let s11 = shifts[y1 * tx_n + x1];
        sf = mix(mix(s00, s10, fx), mix(s01, s11, fx), fy);
    }

    let dr0 = (cy * 2u) * width;
    let dr1 = (cy * 2u + 1u) * width;
    let dx0 = cx * 2u;

    let rx = floor(sf.x + 0.5);
    let ry = floor(sf.y + 0.5);
    if abs(sf.x - rx) < 0.02 && abs(sf.y - ry) < 0.02 {
        let w_i = i32(width);
        let h_i = i32(height);
        let scx = i32(cx) + i32(rx);
        let scy = i32(cy) + i32(ry);
        let in_bounds = scx >= 0 && scx < i32(cells_x) && scy >= 0 && scy < i32(cells_y);
        let sy0 = fold_i(2 * scy, h_i);
        let sy1 = fold_i(i32(sy0) + 1, h_i);
        let sx0 = fold_i(2 * scx, w_i);
        let sx1 = fold_i(i32(sx0) + 1, w_i);
        let sr0 = sy0 * width;
        let sr1 = sy1 * width;
        dst_bayer[dr0 + dx0] = src_bayer[sr0 + sx0];
        dst_bayer[dr0 + dx0 + 1u] = src_bayer[sr0 + sx1];
        dst_bayer[dr1 + dx0] = src_bayer[sr1 + sx0];
        dst_bayer[dr1 + dx0 + 1u] = src_bayer[sr1 + sx1];
        let peak = src_peak[(sy0 >> 1u) * cells_x + (sx0 >> 1u)];
        dst_cw[cy * cells_x + cx] = select(NO_DATA, clip_weight(peak, p.cfg.x, p.cfg.y), in_bounds);
        return;
    }

    let bx = i32(floor(sf.x));
    let by = i32(floor(sf.y));
    let fx = sf.x - f32(bx);
    let fy = sf.y - f32(by);
    let wx = catmull_weights(fx);
    let wy = catmull_weights(fy);
    let cx_max = i32(cells_x) - 1;
    let cy_max = i32(cells_y) - 1;
    let bcx = i32(cx) + bx;
    let bcy = i32(cy) + by;
    let in_bounds = bcx >= 0 && (bcx + 1) <= cx_max && bcy >= 0 && (bcy + 1) <= cy_max;

    let pcx0 = u32(clamp(bcx, 0, cx_max));
    let pcx1 = u32(clamp(bcx + 1, 0, cx_max));
    let pcy0 = u32(clamp(bcy, 0, cy_max));
    let pcy1 = u32(clamp(bcy + 1, 0, cy_max));
    let peak = max(
        max(src_peak[pcy0 * cells_x + pcx0], src_peak[pcy0 * cells_x + pcx1]),
        max(src_peak[pcy1 * cells_x + pcx0], src_peak[pcy1 * cells_x + pcx1]),
    );
    dst_cw[cy * cells_x + cx] = select(NO_DATA, clip_weight(peak, p.cfg.x, p.cfg.y), in_bounds);

    let xs = vec4<u32>(
        u32(clamp(bcx - 1, 0, cx_max)) * 2u,
        pcx0 * 2u,
        pcx1 * 2u,
        u32(clamp(bcx + 2, 0, cx_max)) * 2u,
    );
    let ys = vec4<u32>(
        u32(clamp(bcy - 1, 0, cy_max)) * 2u,
        pcy0 * 2u,
        pcy1 * 2u,
        u32(clamp(bcy + 2, 0, cy_max)) * 2u,
    );

    dst_bayer[dr0 + dx0] = sample_catmull_phase(xs, ys, wx, wy, 0u, 0u, width);
    dst_bayer[dr0 + dx0 + 1u] = sample_catmull_phase(xs, ys, wx, wy, 1u, 0u, width);
    dst_bayer[dr1 + dx0] = sample_catmull_phase(xs, ys, wx, wy, 0u, 1u, width);
    dst_bayer[dr1 + dx0 + 1u] = sample_catmull_phase(xs, ys, wx, wy, 1u, 1u, width);
}
"#;

pub(super) const GROUP_ACCUM_WGSL: &str = r#"
struct Params {
    // [width, height, is_anchor, 0]
    dims: vec4<u32>,
    // [group_gain, 0, 0, 0]
    cfg: vec4<f32>,
}

@group(0) @binding(0) var<storage, read> warped_bayer: array<f32>;
// Negative where the frame has no data.
@group(0) @binding(1) var<storage, read> warped_cw: array<f32>;
@group(0) @binding(2) var<storage, read> anchor_bayer: array<f32>;
@group(0) @binding(3) var<storage, read_write> accum: array<f32>;
// group_state: .x = weight_sum, .y = clip_sum, .z = anchor_cw,
//              .w = frames without data
@group(0) @binding(4) var<storage, read_write> state: array<vec4<f32>>;
@group(0) @binding(5) var<uniform> p: Params;

fn raw_sigma(val: f32, gain: f32) -> f32 {
    let g = max(gain, 1.0);
    let r = 0.6 + 0.25 * g;
    return sqrt(r * r + 0.12 * g * max(val, 0.0));
}

@compute @workgroup_size(16, 16, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let width = p.dims.x;
    let height = p.dims.y;
    let cells_x = width >> 1u;
    let cells_y = height >> 1u;
    let cx = gid.x;
    let cy = gid.y;
    if cx >= cells_x || cy >= cells_y {
        return;
    }

    let cidx = cy * cells_x + cx;
    let cw = warped_cw[cidx];
    let r0 = (cy * 2u) * width;
    let r1 = (cy * 2u + 1u) * width;
    let x0 = cx * 2u;
    let x1 = x0 + 1u;

    let c00 = warped_bayer[r0 + x0];
    let c10 = warped_bayer[r0 + x1];
    let c01 = warped_bayer[r1 + x0];
    let c11 = warped_bayer[r1 + x1];

    if p.dims.z != 0u {
        let w = max(cw, 0.0);
        state[cidx] = vec4<f32>(w, w, cw, select(0.0, 1.0, cw < 0.0));
        accum[r0 + x0] = c00 * w;
        accum[r0 + x1] = c10 * w;
        accum[r1 + x0] = c01 * w;
        accum[r1 + x1] = c11 * w;
        return;
    }

    var st = state[cidx];
    let acw = st.z;
    if cw <= 0.0 || acw == 0.0 {
        if cw < 0.0 {
            state[cidx].w = st.w + 1.0;
        }
        return;
    }
    let mean_c = 0.25 * (c00 + c10 + c01 + c11);

    var anchor_gate = 1.0;
    var mean_a = mean_c;
    if acw > 0.0 {
        let t_a = clamp(acw / 0.15, 0.0, 1.0);
        anchor_gate = t_a * t_a * (3.0 - 2.0 * t_a);
        let a00 = anchor_bayer[r0 + x0];
        let a10 = anchor_bayer[r0 + x1];
        let a01 = anchor_bayer[r1 + x0];
        let a11 = anchor_bayer[r1 + x1];
        mean_a = 0.25 * (a00 + a10 + a01 + a11);
    } else if st.x > 0.0 {
        // The anchor has no data here: what the group holds so far stands in
        // for it.
        mean_a = 0.25 * (accum[r0 + x0] + accum[r0 + x1] + accum[r1 + x0] + accum[r1 + x1]) / st.x;
    }
    st.y = st.y + cw * anchor_gate;
    let diff = abs(mean_c - mean_a);
    let sigma = raw_sigma(mean_a, p.cfg.x) * 0.7071;
    let ratio = diff / max(3.2 * sigma, 1.0);
    let r2 = ratio * ratio;
    let raw_w = 1.0 / (1.0 + r2 * r2);
    let w_motion = max((raw_w - 0.05) / 0.95, 0.0);

    let w_tot = cw * w_motion * anchor_gate;
    st.x = st.x + w_tot;
    state[cidx] = st;
    accum[r0 + x0] = accum[r0 + x0] + c00 * w_tot;
    accum[r0 + x1] = accum[r0 + x1] + c10 * w_tot;
    accum[r1 + x0] = accum[r1 + x0] + c01 * w_tot;
    accum[r1 + x1] = accum[r1 + x1] + c11 * w_tot;
}
"#;

pub(super) const NORM_GROUP_WGSL: &str = r#"
struct Params {
    // [width, height, 0, 0]
    dims: vec4<u32>,
    // [inv_frame_count, frame_count, 0, 0]
    cfg: vec4<f32>,
}

@group(0) @binding(0) var<storage, read_write> accum: array<f32>;
@group(0) @binding(1) var<storage, read_write> state: array<vec4<f32>>;
@group(0) @binding(2) var<uniform> p: Params;

@compute @workgroup_size(16, 16, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let width = p.dims.x;
    let height = p.dims.y;
    let cells_x = width >> 1u;
    let cells_y = height >> 1u;
    let cx = gid.x;
    let cy = gid.y;
    if cx >= cells_x || cy >= cells_y {
        return;
    }

    let cidx = cy * cells_x + cx;
    var st = state[cidx];
    if st.w > 0.0 {
        // Only the frames with data here can say that it clipped.
        let seen = p.cfg.y - st.w;
        st.y = select(1.0, st.y / max(seen, 1.0), seen > 0.0);
    } else {
        st.y = st.y * p.cfg.x;
    }
    state[cidx] = st;
    if st.x > 1e-6 {
        let inv = 1.0 / st.x;
        let r0 = (cy * 2u) * width;
        let r1 = (cy * 2u + 1u) * width;
        let x0 = cx * 2u;
        accum[r0 + x0] = accum[r0 + x0] * inv;
        accum[r0 + x0 + 1u] = accum[r0 + x0 + 1u] * inv;
        accum[r1 + x0] = accum[r1 + x0] * inv;
        accum[r1 + x0 + 1u] = accum[r1 + x0 + 1u] * inv;
    }
}
"#;

pub(super) const HDR_MERGE_WGSL: &str = r#"
struct Params {
    // [width, height, is_ref, is_shortest]
    dims: vec4<u32>,
    // [g_exp, ref_exp, g_gain, ref_gain]
    cfg: vec4<f32>,
    // [clip_rad_ref, g_clip_level, 0, 0]
    cfg2: vec4<f32>,
}

@group(0) @binding(0) var<storage, read> g_mean: array<f32>;
@group(0) @binding(1) var<storage, read> g_state: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read_write> hdr_num: array<f32>;
// hdr_state: .x = hdr_w, .y = ceil_rad (replaced with clip_blend in FINALIZE_HDR),
//            .z = sum_w_cells, .w = best_unclipped_conf
@group(0) @binding(3) var<storage, read_write> hdr_state: array<vec4<f32>>;
@group(0) @binding(4) var<uniform> p: Params;

fn raw_sigma(val: f32, gain: f32) -> f32 {
    let g = max(gain, 1.0);
    let r = 0.6 + 0.25 * g;
    return sqrt(r * r + 0.12 * g * max(val, 0.0));
}

@compute @workgroup_size(16, 16, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let width = p.dims.x;
    let height = p.dims.y;
    let cells_x = width >> 1u;
    let cells_y = height >> 1u;
    let cx = gid.x;
    let cy = gid.y;
    if cx >= cells_x || cy >= cells_y {
        return;
    }

    let cidx = cy * cells_x + cx;
    let gst = g_state[cidx];
    var hst = hdr_state[cidx];
    let w_cells = gst.x;
    let is_ref = p.dims.z != 0u;

    if is_ref {
        hst.y = p.cfg2.y;
    } else {
        let t_gc = clamp((1.0 - gst.y) / 0.50, 0.0, 1.0);
        let g_clip_amt = t_gc * t_gc * (3.0 - 2.0 * t_gc);
        if g_clip_amt > 0.0 {
            hst.y = mix(hst.y, max(hst.y, p.cfg2.y), g_clip_amt);
        }
    }

    if w_cells <= 1e-5 {
        hdr_state[cidx] = hst;
        return;
    }

    let r0 = (cy * 2u) * width;
    let r1 = (cy * 2u + 1u) * width;
    let x0 = cx * 2u;
    let x1 = x0 + 1u;
    let g00 = g_mean[r0 + x0];
    let g10 = g_mean[r0 + x1];
    let g01 = g_mean[r1 + x0];
    let g11 = g_mean[r1 + x1];

    var w_ghost = 1.0;
    if !is_ref && hst.x > 1e-5 && hst.z > 0.5 && hst.w > 0.05 {
        let a_num = 0.25 * (hdr_num[r0 + x0] + hdr_num[r0 + x1] + hdr_num[r1 + x0] + hdr_num[r1 + x1]);
        let rad_acc = a_num / hst.x;
        let a_g = 0.25 * (g00 + g10 + g01 + g11);
        let rad_g = a_g / p.cfg.x;
        if rad_acc * p.cfg.y > 16.0 && a_g > 16.0 {
            let ref_g = max(p.cfg.w, 1.0);
            let r_read = 0.6 + 0.25 * ref_g;
            let var_acc = (r_read * r_read * hst.z) / (hst.x * hst.x)
                + (0.12 * ref_g * max(rad_acc, 0.0)) / hst.x;
            let sig_g = raw_sigma(a_g, p.cfg.z) / (p.cfg.x * sqrt(w_cells));
            let sig_comb = sqrt(var_acc + sig_g * sig_g);
            let ratio = abs(rad_g - rad_acc) / max(4.5 * sig_comb, 1e-7);
            let r2 = ratio * ratio;
            let raw_ghost = 1.0 / (1.0 + r2 * r2);
            let t_c = clamp((hst.w - 0.05) / 0.65, 0.0, 1.0);
            let conf = t_c * t_c * (3.0 - 2.0 * t_c);
            w_ghost = 1.0 - conf * (1.0 - raw_ghost);
        }
    }

    if !is_ref && p.cfg.x < p.cfg.y * 0.95 && hst.w < 0.85 {
        let clip_rad_ref = p.cfg2.x;
        let peak_g = max(max(g00, g10), max(g01, g11));
        let rad_peak_g = peak_g / p.cfg.x;
        let t_val = clamp((rad_peak_g - 0.68 * clip_rad_ref) / max(0.30 * clip_rad_ref, 1e-7), 0.0, 1.0);
        let w_down = t_val * t_val * (3.0 - 2.0 * t_val);
        let t_cl = clamp((0.85 - hst.w) / 0.85, 0.0, 1.0);
        let clip_amt = t_cl * t_cl * (3.0 - 2.0 * t_cl);
        w_ghost = w_ghost * (1.0 - clip_amt * (1.0 - w_down));
    }
    w_ghost = max((w_ghost - 0.05) / 0.95, 0.0);

    let eff_cells = w_cells * w_ghost;
    hst.x = hst.x + eff_cells * p.cfg.x;
    hst.z = hst.z + eff_cells;
    hst.w = max(hst.w, gst.y * w_ghost);
    hdr_state[cidx] = hst;
    hdr_num[r0 + x0] = hdr_num[r0 + x0] + g00 * eff_cells;
    hdr_num[r0 + x1] = hdr_num[r0 + x1] + g10 * eff_cells;
    hdr_num[r1 + x0] = hdr_num[r1 + x0] + g01 * eff_cells;
    hdr_num[r1 + x1] = hdr_num[r1 + x1] + g11 * eff_cells;
}
"#;

pub(super) const FINALIZE_HDR_WGSL: &str = r#"
struct Params {
    // [width, height, single_mode, 0]
    dims: vec4<u32>,
    // [clip_level, inv_exp, clip, clip_taper]
    cfg: vec4<f32>,
}

@group(0) @binding(0) var<storage, read_write> bayer: array<f32>;
@group(0) @binding(1) var<storage, read_write> hdr_state: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read> peak_single: array<f32>;
@group(0) @binding(3) var<uniform> p: Params;

@compute @workgroup_size(16, 16, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let width = p.dims.x;
    let height = p.dims.y;
    let cells_x = width >> 1u;
    let cells_y = height >> 1u;
    let cx = gid.x;
    let cy = gid.y;
    if cx >= cells_x || cy >= cells_y {
        return;
    }

    let cidx = cy * cells_x + cx;
    let r0 = (cy * 2u) * width;
    let r1 = (cy * 2u + 1u) * width;
    let x0 = cx * 2u;
    let x1 = x0 + 1u;

    if p.dims.z != 0u {
        let peak = peak_single[cidx];
        let t = clamp((p.cfg.z - peak) / p.cfg.w, 0.0, 1.0);
        let cw = t * t * (3.0 - 2.0 * t);
        hdr_state[cidx] = vec4<f32>(cw, clamp(1.0 - cw, 0.0, 1.0), 0.0, 0.0);
        if cw <= 1e-4 {
            bayer[r0 + x0] = p.cfg.x;
            bayer[r0 + x1] = p.cfg.x;
            bayer[r1 + x0] = p.cfg.x;
            bayer[r1 + x1] = p.cfg.x;
        } else {
            bayer[r0 + x0] = bayer[r0 + x0] * p.cfg.y;
            bayer[r0 + x1] = bayer[r0 + x1] * p.cfg.y;
            bayer[r1 + x0] = bayer[r1 + x0] * p.cfg.y;
            bayer[r1 + x1] = bayer[r1 + x1] * p.cfg.y;
        }
        return;
    }

    var hst = hdr_state[cidx];
    let w = hst.x;
    let ceil_rad = hst.y;
    let conf = hst.w;
    let t_fb = clamp((0.25 - conf) / 0.25, 0.0, 1.0);
    let fb_s = t_fb * t_fb * (3.0 - 2.0 * t_fb);
    let prior_w = 0.10 * p.cfg.y * fb_s;
    let denom = w + prior_w;
    if denom > 1e-6 {
        let inv = 1.0 / denom;
        let add = prior_w * ceil_rad;
        bayer[r0 + x0] = (bayer[r0 + x0] + add) * inv;
        bayer[r0 + x1] = (bayer[r0 + x1] + add) * inv;
        bayer[r1 + x0] = (bayer[r1 + x0] + add) * inv;
        bayer[r1 + x1] = (bayer[r1 + x1] + add) * inv;
    } else {
        bayer[r0 + x0] = ceil_rad;
        bayer[r0 + x1] = ceil_rad;
        bayer[r1 + x0] = ceil_rad;
        bayer[r1 + x1] = ceil_rad;
    }
    let t_cb = clamp((0.50 - conf) / 0.50, 0.0, 1.0);
    hst.y = t_cb * t_cb * (3.0 - 2.0 * t_cb);
    hdr_state[cidx] = hst;
}
"#;

pub(super) const BPC_LSC_WGSL: &str = r#"
struct Params {
    // [width, height, red_x, red_y]
    dims0: vec4<u32>,
    // [blue_x, blue_y, do_bpc, 0]
    dims1: vec4<u32>,
    // [sigma_floor, 0, 0, 0]
    cfg: vec4<f32>,
    shading: array<vec4<f32>, 221>,
}

@group(0) @binding(0) var<storage, read> src: array<f32>;
@group(0) @binding(1) var<storage, read_write> dst: array<f32>;
@group(0) @binding(2) var<uniform> p: Params;

const SHADING_COLS: u32 = 17u;
const SHADING_ROWS: u32 = 13u;

fn fold_i(idx: i32, length: i32) -> u32 {
    var f = idx;
    if f < 0 {
        f = f + 2 * ((1 - f) / 2);
    } else if f >= length {
        f = f - 2 * ((f - length) / 2 + 1);
    }
    return u32(clamp(f, 0, length - 1));
}

fn shading_at(cx: u32, cy: u32, cells_x: u32, cells_y: u32) -> vec3<f32> {
    let u = (f32(cx) + 0.5) / f32(cells_x) * f32(SHADING_COLS - 1u);
    let v = (f32(cy) + 0.5) / f32(cells_y) * f32(SHADING_ROWS - 1u);
    let lx = min(u32(u), SHADING_COLS - 2u);
    let ty = min(u32(v), SHADING_ROWS - 2u);
    let fx = u - f32(lx);
    let fy = v - f32(ty);
    let i00 = ty * SHADING_COLS + lx;
    let top = mix(p.shading[i00].xyz, p.shading[i00 + 1u].xyz, fx);
    let bot = mix(p.shading[i00 + SHADING_COLS].xyz, p.shading[i00 + SHADING_COLS + 1u].xyz, fx);
    return mix(top, bot, fy);
}

@compute @workgroup_size(16, 16, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let width = p.dims0.x;
    let height = p.dims0.y;
    let x = gid.x;
    let y = gid.y;
    if x >= width || y >= height {
        return;
    }

    let yc = y * width;
    var val = src[yc + x];

    if p.dims1.z != 0u {
        let w_i = i32(width);
        let h_i = i32(height);
        let xm2 = fold_i(i32(x) - 2, w_i);
        let xp2 = fold_i(i32(x) + 2, w_i);
        let ym2 = fold_i(i32(y) - 2, h_i) * width;
        let yp2 = fold_i(i32(y) + 2, h_i) * width;

        let n0 = src[ym2 + xm2];
        let n1 = src[ym2 + x];
        let n2 = src[ym2 + xp2];
        let n3 = src[yc + xm2];
        let n4 = src[yc + xp2];
        let n5 = src[yp2 + xm2];
        let n6 = src[yp2 + x];
        let n7 = src[yp2 + xp2];

        let min_n = min(min(min(n0, n1), min(n2, n3)), min(min(n4, n5), min(n6, n7)));
        let max_n = max(max(max(n0, n1), max(n2, n3)), max(max(n4, n5), max(n6, n7)));
        let spread = max_n - min_n;
        let tol_hi = max(max(0.40 * abs(max_n), 1.1 * spread), 5.5 * p.cfg.x);
        let tol_lo = max(max(0.40 * abs(min_n), 1.1 * spread), 5.5 * p.cfg.x);
        if val > max_n + tol_hi {
            val = max_n;
        } else if val < min_n - tol_lo && val < 0.35 * min_n && spread < 0.55 * max(max_n, 1e-6) {
            val = min_n;
        }
    }

    let shade = shading_at(x >> 1u, y >> 1u, width >> 1u, height >> 1u);
    let rx = p.dims0.z;
    let ry = p.dims0.w;
    let bx = p.dims1.x;
    let by = p.dims1.y;
    var gain = shade.y;
    if (x & 1u) == rx && (y & 1u) == ry {
        gain = shade.x;
    } else if (x & 1u) == bx && (y & 1u) == by {
        gain = shade.z;
    }
    dst[yc + x] = val * gain;
}
"#;

pub(super) const DEMOSAIC_GREEN_WGSL: &str = r#"
struct Params {
    // [width, height, red_x, red_y]
    dims0: vec4<u32>,
    // [blue_x, blue_y, 0, 0]
    dims1: vec4<u32>,
}

@group(0) @binding(0) var<storage, read> bayer: array<f32>;
@group(0) @binding(1) var<storage, read_write> green_out: array<f32>;
@group(0) @binding(2) var<uniform> p: Params;

fn fold_i(idx: i32, length: i32) -> u32 {
    var f = idx;
    if f < 0 {
        f = f + 2 * ((1 - f) / 2);
    } else if f >= length {
        f = f - 2 * ((f - length) / 2 + 1);
    }
    return u32(clamp(f, 0, length - 1));
}

@compute @workgroup_size(16, 16, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let width = p.dims0.x;
    let height = p.dims0.y;
    let x = gid.x;
    let y = gid.y;
    if x >= width || y >= height {
        return;
    }
    let px = x & 1u;
    let py = y & 1u;
    let is_r = px == p.dims0.z && py == p.dims0.w;
    let is_b = px == p.dims1.x && py == p.dims1.y;
    let yc = y * width;
    if !is_r && !is_b {
        green_out[yc + x] = max(bayer[yc + x], 0.0);
        return;
    }

    let w_i = i32(width);
    let h_i = i32(height);
    let xm2 = fold_i(i32(x) - 2, w_i);
    let xm1 = fold_i(i32(x) - 1, w_i);
    let xp1 = fold_i(i32(x) + 1, w_i);
    let xp2 = fold_i(i32(x) + 2, w_i);
    let ym2 = fold_i(i32(y) - 2, h_i) * width;
    let ym1 = fold_i(i32(y) - 1, h_i) * width;
    let yp1 = fold_i(i32(y) + 1, h_i) * width;
    let yp2 = fold_i(i32(y) + 2, h_i) * width;

    let c = bayer[yc + x];
    let gl = bayer[yc + xm1];
    let gr = bayer[yc + xp1];
    let gu = bayer[ym1 + x];
    let gd = bayer[yp1 + x];
    let cll = bayer[yc + xm2];
    let crr = bayer[yc + xp2];
    let cuu = bayer[ym2 + x];
    let cdd = bayer[yp2 + x];

    let lap_h = 2.0 * c - cll - crr;
    let lap_v = 2.0 * c - cuu - cdd;
    let dh = abs(gl - gr) + abs(lap_h) + 1e-6;
    let dv = abs(gu - gd) + abs(lap_v) + 1e-6;
    let gh = 0.5 * (gl + gr) + 0.25 * lap_h;
    let gv = 0.5 * (gu + gd) + 0.25 * lap_v;
    let wh = (dv * dv) / (dh * dh + dv * dv);
    let g_est = wh * gh + (1.0 - wh) * gv;
    let g_hi = max(max(gl, gr), max(gu, gd)) * 1.05 + 1e-5;
    let g_lo = min(min(gl, gr), min(gu, gd)) * 0.95;
    green_out[yc + x] = clamp(g_est, max(g_lo, 0.0), max(g_hi, 0.0));
}
"#;

pub(super) const DEMOSAIC_WB_WGSL: &str = r#"
struct Params {
    // [width, height, red_x, red_y]
    dims0: vec4<u32>,
    // [blue_x, blue_y, 0, 0]
    dims1: vec4<u32>,
    // [wb_r * scale, wb_g * scale, wb_b * scale, digital]
    wb: vec4<f32>,
    // [sat_r, sat_g, sat_b, 0]
    sat: vec4<f32>,
}

@group(0) @binding(0) var<storage, read> bayer: array<f32>;
@group(0) @binding(1) var<storage, read> green: array<f32>;
@group(0) @binding(2) var<storage, read_write> ycocg_out: array<vec2<u32>>;
@group(0) @binding(3) var<uniform> p: Params;

fn fold_i(idx: i32, length: i32) -> u32 {
    var f = idx;
    if f < 0 {
        f = f + 2 * ((1 - f) / 2);
    } else if f >= length {
        f = f - 2 * ((f - length) / 2 + 1);
    }
    return u32(clamp(f, 0, length - 1));
}

fn lift_gain(peak: f32, digital: f32) -> f32 {
    if digital <= 1.0 {
        return digital;
    }
    let p = max(peak, 0.0);
    let k = max(digital / 2.40 - 1.0, 0.0);
    return digital / (1.0 + k * p);
}

@compute @workgroup_size(16, 16, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let width = p.dims0.x;
    let height = p.dims0.y;
    let x = gid.x;
    let y = gid.y;
    if x >= width || y >= height {
        return;
    }

    let w_i = i32(width);
    let h_i = i32(height);
    let xm1 = fold_i(i32(x) - 1, w_i);
    let xp1 = fold_i(i32(x) + 1, w_i);
    let ym1 = fold_i(i32(y) - 1, h_i) * width;
    let yc = y * width;
    let yp1 = fold_i(i32(y) + 1, h_i) * width;

    let gc = green[yc + x];
    let px = x & 1u;
    let py = y & 1u;
    let is_r = px == p.dims0.z && py == p.dims0.w;
    let is_b = px == p.dims1.x && py == p.dims1.y;

    var r_val: f32;
    var b_val: f32;
    if is_r || is_b {
        let c_tl = bayer[ym1 + xm1];
        let c_tr = bayer[ym1 + xp1];
        let c_bl = bayer[yp1 + xm1];
        let c_br = bayer[yp1 + xp1];
        let g_tl = green[ym1 + xm1];
        let g_tr = green[ym1 + xp1];
        let g_bl = green[yp1 + xm1];
        let g_br = green[yp1 + xp1];
        let d1 = abs(c_tl - c_br) + abs(g_tl - 2.0 * gc + g_br) + 1e-6;
        let d2 = abs(c_tr - c_bl) + abs(g_tr - 2.0 * gc + g_bl) + 1e-6;
        let w1 = (d2 * d2) / (d1 * d1 + d2 * d2);
        let diff1 = 0.5 * ((c_tl - g_tl) + (c_br - g_br));
        let diff2 = 0.5 * ((c_tr - g_tr) + (c_bl - g_bl));
        let other = gc + w1 * diff1 + (1.0 - w1) * diff2;
        if is_r {
            r_val = bayer[yc + x];
            b_val = other;
        } else {
            r_val = other;
            b_val = bayer[yc + x];
        }
    } else {
        let dh_diff = 0.5 * ((bayer[yc + xm1] - green[yc + xm1]) + (bayer[yc + xp1] - green[yc + xp1]));
        let dv_diff = 0.5 * ((bayer[ym1 + x] - green[ym1 + x]) + (bayer[yp1 + x] - green[yp1 + x]));
        if py == p.dims0.w {
            r_val = gc + dh_diff;
            b_val = gc + dv_diff;
        } else {
            r_val = gc + dv_diff;
            b_val = gc + dh_diff;
        }
    }

    let digital = p.wb.w;
    var rl = max(r_val, 0.0) * p.wb.x;
    var gl = max(gc, 0.0) * p.wb.y;
    var bl = max(b_val, 0.0) * p.wb.z;

    let cr = clamp((rl - 0.86 * p.sat.x) / max(0.14 * p.sat.x, 1e-4), 0.0, 1.0);
    let cg = clamp((gl - 0.86 * p.sat.y) / max(0.14 * p.sat.y, 1e-4), 0.0, 1.0);
    let cb = clamp((bl - 0.86 * p.sat.z) / max(0.14 * p.sat.z, 1e-4), 0.0, 1.0);
    let max_c = max(max(cr, cg), cb);
    let min_c = min(min(cr, cg), cb);
    if max_c > 0.0 && min_c < 0.99 {
        var held_max = 0.0;
        var held_min = 1e30;
        var held_any = false;
        if cr < 0.95 { held_max = max(held_max, rl); held_min = min(held_min, rl); held_any = true; }
        if cg < 0.95 { held_max = max(held_max, gl); held_min = min(held_min, gl); held_any = true; }
        if cb < 0.95 { held_max = max(held_max, bl); held_min = min(held_min, bl); held_any = true; }
        if held_any && held_max > 1e-5 {
            let ratio = clamp(held_min / held_max, 0.0, 1.0);
            let t_n = clamp((ratio - 0.25) / 0.40, 0.0, 1.0);
            let neutral = t_n * t_n * (3.0 - 2.0 * t_n);
            let rec_val = mix(held_min, held_max, 0.5 + 0.5 * neutral);
            if cr > 0.0 && rec_val > rl { rl = mix(rl, rec_val, cr); }
            if cg > 0.0 && rec_val > gl { gl = mix(gl, rec_val, cg); }
            if cb > 0.0 && rec_val > bl { bl = mix(bl, rec_val, cb); }
        }
    }

    let peak = max(max(rl, gl), bl);
    let lg = lift_gain(peak, digital);
    let r = max(rl, 0.0) * lg;
    let g = max(gl, 0.0) * lg;
    let b = max(bl, 0.0) * lg;

    let sr = sqrt(max(r, 0.0));
    let sg = sqrt(max(g, 0.0));
    let sb = sqrt(max(b, 0.0));
    let y_v = 0.25 * sr + 0.5 * sg + 0.25 * sb;
    let co_v = sr - sb;
    let cg_v = sg - 0.5 * (sr + sb);
    ycocg_out[yc + x] = vec2<u32>(pack2x16float(vec2<f32>(y_v, co_v)), pack2x16float(vec2<f32>(cg_v, 0.0)));
}
"#;

pub(super) const DENOISE_WGSL: &str = r#"
struct Params {
    // [width, height, stride, is_final]
    dims: vec4<u32>,
    // [inv_2sc2, inv_2syg2, inv_2sy2, chroma_blend]
    cfg0: vec4<f32>,
    // [luma_blend, shadow_chroma_floor, shadow_chroma_min_keep, 0]
    cfg1: vec4<f32>,
}

@group(0) @binding(0) var<storage, read> src: array<vec2<u32>>;
@group(0) @binding(1) var<storage, read_write> dst: array<vec2<u32>>;
@group(0) @binding(2) var<uniform> p: Params;

fn load_ycocg(idx: u32) -> vec3<f32> {
    let raw = src[idx];
    let a = unpack2x16float(raw.x);
    let b = unpack2x16float(raw.y);
    return vec3<f32>(a.x, a.y, b.x);
}

@compute @workgroup_size(16, 16, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let width = p.dims.x;
    let height = p.dims.y;
    let x = gid.x;
    let y = gid.y;
    if x >= width || y >= height {
        return;
    }

    let c_idx = y * width + x;
    let center = load_ycocg(c_idx);
    let step = i32(p.dims.z);
    let is_final = p.dims.w != 0u;
    let do_luma = p.cfg1.x > 0.01;
    let w_max = i32(width) - 1;
    let h_max = i32(height) - 1;

    var sum_co = 0.0;
    var sum_cg = 0.0;
    var sum_wc = 0.0;
    var sum_y = 0.0;
    var sum_wy = 0.0;
    var max_ny = center.x;

    for (var ky = -1; ky <= 1; ky = ky + 1) {
        let ny = u32(clamp(i32(y) + ky * step, 0, h_max));
        let wy_s = select(0.5, 1.0, ky == 0);
        for (var kx = -1; kx <= 1; kx = kx + 1) {
            let nx = u32(clamp(i32(x) + kx * step, 0, w_max));
            let sw = wy_s * select(0.5, 1.0, kx == 0);
            let n = load_ycocg(ny * width + nx);
            max_ny = max(max_ny, n.x);
            let dy = n.x - center.x;
            let dco = n.y - center.y;
            let dcg = n.z - center.z;
            let dy2 = dy * dy;
            let dc2 = dco * dco + dcg * dcg;
            let wc = sw * exp(-(dy2 * p.cfg0.y + dc2 * p.cfg0.x));
            sum_co = sum_co + n.y * wc;
            sum_cg = sum_cg + n.z * wc;
            sum_wc = sum_wc + wc;
            if do_luma {
                let wy = sw * exp(-(dy2 * p.cfg0.z));
                sum_y = sum_y + n.x * wy;
                sum_wy = sum_wy + wy;
            }
        }
    }

    let filt_co = sum_co / max(sum_wc, 1e-6);
    let filt_cg = sum_cg / max(sum_wc, 1e-6);
    var out_co = mix(center.y, filt_co, p.cfg0.w);
    var out_cg = mix(center.z, filt_cg, p.cfg0.w);
    var out_y = center.x;
    if do_luma {
        let filt_y = sum_y / max(sum_wy, 1e-6);
        out_y = mix(center.x, filt_y, p.cfg1.x);
    }
    if is_final && out_cg < -0.04 && max_ny > 0.78 && (max_ny - out_y) > 0.22 {
        let purity = clamp(1.0 - abs(out_co) / max(-out_cg * 1.6, 1e-4), 0.0, 1.0);
        let edge_str = clamp((max_ny - out_y - 0.22) / 0.35, 0.0, 1.0);
        let hi_str = clamp((max_ny - 0.78) / 0.25, 0.0, 1.0);
        out_cg = out_cg * (1.0 - 0.65 * purity * edge_str * hi_str);
    }
    if is_final && p.cfg1.y > 0.001 {
        let t = clamp(out_y / p.cfg1.y, 0.0, 1.0);
        let keep = p.cfg1.z + (1.0 - p.cfg1.z) * (t * t * (3.0 - 2.0 * t));
        out_co = out_co * keep;
        out_cg = out_cg * keep;
    }

    dst[c_idx] = vec2<u32>(pack2x16float(vec2<f32>(out_y, out_co)), pack2x16float(vec2<f32>(out_cg, 0.0)));
}
"#;

pub(super) const LTM_DS_HIST_WGSL: &str = r#"
struct Params {
    // [width, height, dw, dh]
    dims: vec4<u32>,
    // [hist_min, hist_scale, 0, 0]
    cfg: vec4<f32>,
}

@group(0) @binding(0) var<storage, read> ycocg: array<vec2<u32>>;
@group(0) @binding(1) var<storage, read_write> luma_ds: array<vec2<f32>>;
@group(0) @binding(2) var<storage, read_write> hist: array<atomic<u32>>;
@group(0) @binding(3) var<uniform> p: Params;

fn ycocg_to_luma(raw: vec2<u32>) -> f32 {
    let a = unpack2x16float(raw.x);
    let b = unpack2x16float(raw.y);
    let y = a.x;
    let co = a.y;
    let cg = b.x;
    let t = y - 0.5 * cg;
    let sr = max(t + 0.5 * co, 0.0);
    let sg = max(y + 0.5 * cg, 0.0);
    let sb = max(t - 0.5 * co, 0.0);
    return max(0.2126 * (sr * sr) + 0.7152 * (sg * sg) + 0.0722 * (sb * sb), 1e-4);
}

var<workgroup> local_hist: array<atomic<u32>, 256>;

@compute @workgroup_size(16, 16, 1)
fn main(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(local_invocation_index) tid: u32,
) {
    atomicStore(&local_hist[tid], 0u);
    workgroupBarrier();

    let dw = p.dims.z;
    let dh = p.dims.w;
    if gid.x < dw && gid.y < dh {
        let width = p.dims.x;
        let height = p.dims.y;
        let x0 = gid.x * 4u;
        let y0 = gid.y * 4u;
        let x1 = min(x0 + 4u, width);
        let y1 = min(y0 + 4u, height);

        var sum = 0.0;
        var cnt = 0.0;
        for (var y = y0; y < y1; y = y + 1u) {
            let row = y * width;
            for (var x = x0; x < x1; x = x + 1u) {
                sum = sum + log2(ycocg_to_luma(ycocg[row + x]));
                cnt = cnt + 1.0;
            }
        }
        let l_val = sum / max(cnt, 1.0);
        luma_ds[gid.y * dw + gid.x] = vec2<f32>(l_val, l_val * l_val);
        let bin = u32(clamp(floor((l_val - p.cfg.x) * p.cfg.y + 0.5), 0.0, 255.0));
        atomicAdd(&local_hist[bin], 1u);
    }

    workgroupBarrier();
    let c = atomicLoad(&local_hist[tid]);
    if c > 0u {
        atomicAdd(&hist[tid], c);
    }
}
"#;

pub(super) const BOX_VEC2_WGSL: &str = r#"
struct Params {
    // [w, h, radius, vertical]
    dims: vec4<u32>,
}

@group(0) @binding(0) var<storage, read> src: array<vec2<f32>>;
@group(0) @binding(1) var<storage, read_write> dst: array<vec2<f32>>;
@group(0) @binding(2) var<uniform> p: Params;

@compute @workgroup_size(16, 16, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = p.dims.x;
    let h = p.dims.y;
    if gid.x >= w || gid.y >= h {
        return;
    }
    let r = i32(p.dims.z);
    let vertical = p.dims.w != 0u;
    var acc = vec2<f32>(0.0, 0.0);
    let diam = f32(2 * r + 1);
    if vertical {
        let h_max = i32(h) - 1;
        for (var d = -r; d <= r; d = d + 1) {
            let sy = u32(clamp(i32(gid.y) + d, 0, h_max));
            acc = acc + src[sy * w + gid.x];
        }
    } else {
        let w_max = i32(w) - 1;
        let row = gid.y * w;
        for (var d = -r; d <= r; d = d + 1) {
            let sx = u32(clamp(i32(gid.x) + d, 0, w_max));
            acc = acc + src[row + sx];
        }
    }
    dst[gid.y * w + gid.x] = acc / diam;
}
"#;

pub(super) const GUIDED_AB_WGSL: &str = r#"
struct Params {
    // [dw, dh, 0, 0]
    dims: vec4<u32>,
    // [eps, 0, 0, 0]
    cfg: vec4<f32>,
}

@group(0) @binding(0) var<storage, read> mean_i_ii: array<vec2<f32>>;
@group(0) @binding(1) var<storage, read_write> ab_out: array<vec2<f32>>;
@group(0) @binding(2) var<uniform> p: Params;

@compute @workgroup_size(16, 16, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dw = p.dims.x;
    let dh = p.dims.y;
    if gid.x >= dw || gid.y >= dh {
        return;
    }
    let idx = gid.y * dw + gid.x;
    let m = mean_i_ii[idx];
    let var_i = max(m.y - m.x * m.x, 0.0);
    let a = var_i / (var_i + p.cfg.x);
    let b = m.x - a * m.x;
    ab_out[idx] = vec2<f32>(a, b);
}
"#;

pub(super) const TONEMAP_WGSL: &str = r#"
struct Params {
    // [width, height, dw, dh]
    dims: vec4<u32>,
    // [ltm_flags (bit0=guided, bit1=dro_fallback), 0, 0, 0]
    flags: vec4<u32>,
    // [shadow_lift_stops, highlight_pull, clarity, shadow_knee]
    ltm: vec4<f32>,
    // [hi_knee, hi_softness, black_anchor, 0]
    ltm2: vec4<f32>,
    ccm0: vec4<f32>,
    ccm1: vec4<f32>,
    ccm2: vec4<f32>,
}

@group(0) @binding(0) var<storage, read> ycocg: array<vec2<u32>>;
@group(0) @binding(1) var<storage, read> mean_ab: array<vec2<f32>>;
@group(0) @binding(2) var<storage, read> hdr_state: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read> tone_lut: array<u32>;
@group(0) @binding(4) var<storage, read_write> srgb_out: array<u32>;
@group(0) @binding(5) var<uniform> p: Params;

const TONE_RANGE: f32 = 4.0;
const TONE_BIT_BASE: u32 = 0x39000000u;
const TONE_BIT_SHIFT: u32 = 16u;

fn tone_lookup(v: f32) -> u32 {
    if !(v > 0.0) {
        return tone_lut[0u];
    }
    let bits = bitcast<u32>(min(v, TONE_RANGE));
    if bits <= TONE_BIT_BASE {
        return tone_lut[0u];
    }
    let idx = min((bits - TONE_BIT_BASE) >> TONE_BIT_SHIFT, 1920u);
    return tone_lut[idx];
}

fn dro_scale(lum: f32) -> f32 {
    let l = max(lum, 0.0);
    let shadow_lift = 1.0 + 0.75 / (1.0 + pow(l / 0.08, 1.3));
    let highlight_roll = 1.0 / (1.0 + max(l - 0.55, 0.0) * 0.35);
    return shadow_lift * highlight_roll;
}

@compute @workgroup_size(16, 16, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let width = p.dims.x;
    let height = p.dims.y;
    let x = gid.x;
    let y = gid.y;
    if x >= width || y >= height {
        return;
    }

    let idx = y * width + x;
    let raw = ycocg[idx];
    let a0 = unpack2x16float(raw.x);
    let b0 = unpack2x16float(raw.y);
    let yv = a0.x;
    let co = a0.y;
    let cg = b0.x;
    let t = yv - 0.5 * cg;
    let sr = max(t + 0.5 * co, 0.0);
    let sg = max(yv + 0.5 * cg, 0.0);
    let sb = max(t - 0.5 * co, 0.0);
    var rgb = vec3<f32>(sr * sr, sg * sg, sb * sb);

    let fl = p.flags.x;
    if (fl & 1u) != 0u {
        let dw = p.dims.z;
        let dh = p.dims.w;
        let u = clamp((f32(x) + 0.5) * 0.25 - 0.5, 0.0, f32(dw - 1u));
        let v = clamp((f32(y) + 0.5) * 0.25 - 0.5, 0.0, f32(dh - 1u));
        let lx = min(u32(u), dw - 1u);
        let lx1 = min(lx + 1u, dw - 1u);
        let ty = min(u32(v), dh - 1u);
        let ty1 = min(ty + 1u, dh - 1u);
        let fx = u - f32(lx);
        let fy = v - f32(ty);
        let ab00 = mean_ab[ty * dw + lx];
        let ab10 = mean_ab[ty * dw + lx1];
        let ab01 = mean_ab[ty1 * dw + lx];
        let ab11 = mean_ab[ty1 * dw + lx1];
        let ab = mix(mix(ab00, ab10, fx), mix(ab01, ab11, fx), fy);

        let lum = max(0.2126 * rgb.x + 0.7152 * rgb.y + 0.0722 * rgb.z, 1e-4);
        let l_log = log2(lum);
        let base_l = ab.x * l_log + ab.y;
        let detail = l_log - base_l;
        let detail_adj = detail * (1.0 + p.ltm.z / (1.0 + detail * detail));
        let s = max(p.ltm.w - base_l, 0.0);
        let t_toe = clamp((base_l - p.ltm2.z) / 2.6, 0.0, 1.0);
        let toe = t_toe * t_toe * (3.0 - 2.0 * t_toe);
        let lift_s = p.ltm.x * toe * (1.0 - exp(-s / 2.2)) * (s / (s + 0.8));
        let h = max(base_l - p.ltm2.x, 0.0);
        let pull_s = p.ltm.y * h * (h / (h + p.ltm2.y));
        let mapped_base = base_l + lift_s - pull_s;
        let delta = clamp(mapped_base + detail_adj - l_log, -3.2, 2.5);
        rgb = rgb * exp2(delta);
    } else if (fl & 2u) != 0u {
        let lum = max(0.2126 * rgb.x + 0.7152 * rgb.y + 0.0722 * rgb.z, 0.0);
        rgb = rgb * dro_scale(lum);
    }

    var colour = vec3<f32>(
        dot(p.ccm0.xyz, rgb),
        dot(p.ccm1.xyz, rgb),
        dot(p.ccm2.xyz, rgb),
    );
    let cells_x = width >> 1u;
    let clip_blend = hdr_state[(y >> 1u) * cells_x + (x >> 1u)].y;
    if clip_blend > 0.0 {
        colour = colour + (vec3<f32>(TONE_RANGE) - colour) * clip_blend;
    }

    let r8 = tone_lookup(colour.x);
    let g8 = tone_lookup(colour.y);
    let b8 = tone_lookup(colour.z);
    srgb_out[idx] = r8 | (g8 << 8u) | (b8 << 16u) | 0xff000000u;
}
"#;

pub(super) const SHARPEN_ORIENT_WGSL: &str = r#"
struct Params {
    // [width, height, out_w, out_h]
    dims0: vec4<u32>,
    // [crop_x, crop_y, crop_w, crop_h]
    crop: vec4<u32>,
    // [rotation, mirror, do_sharpen, 0]
    orient: vec4<u32>,
    // [amount, coring, max_delta, 0]
    sharp: vec4<f32>,
}

@group(0) @binding(0) var<storage, read> srgb_in: array<u32>;
@group(0) @binding(1) var<storage, read_write> out_rgba: array<u32>;
@group(0) @binding(2) var<uniform> p: Params;

fn unpack_luma(px: u32) -> f32 {
    let r = f32(px & 0xffu);
    let g = f32((px >> 8u) & 0xffu);
    let b = f32((px >> 16u) & 0xffu);
    return (0.2126 * r + 0.7152 * g + 0.0722 * b) * (1.0 / 255.0);
}

@compute @workgroup_size(16, 16, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let crop_w = p.crop.z;
    let crop_h = p.crop.w;
    if gid.x >= crop_w || gid.y >= crop_h {
        return;
    }

    let width = p.dims0.x;
    let height = p.dims0.y;
    let out_w = p.dims0.z;
    let ux = p.crop.x + gid.x;
    let uy = p.crop.y + gid.y;
    let mirror = p.orient.y != 0u;
    let rx = select(ux, out_w - 1u - ux, mirror);
    let ry = uy;
    let rot = p.orient.x;

    var sx: u32;
    var sy: u32;
    if rot == 90u {
        sx = ry;
        sy = height - 1u - rx;
    } else if rot == 180u {
        sx = width - 1u - rx;
        sy = height - 1u - ry;
    } else if rot == 270u {
        sx = width - 1u - ry;
        sy = rx;
    } else {
        sx = rx;
        sy = ry;
    }

    let center_px = srgb_in[sy * width + sx];
    var out_px = center_px;

    if p.orient.z != 0u {
        let xm = select(sx - 1u, 0u, sx == 0u);
        let xp = min(sx + 1u, width - 1u);
        let ym = select(sy - 1u, 0u, sy == 0u) * width;
        let yc = sy * width;
        let yp = min(sy + 1u, height - 1u) * width;

        let l00 = unpack_luma(srgb_in[ym + xm]);
        let l10 = unpack_luma(srgb_in[ym + sx]);
        let l20 = unpack_luma(srgb_in[ym + xp]);
        let l01 = unpack_luma(srgb_in[yc + xm]);
        let lc = unpack_luma(center_px);
        let l21 = unpack_luma(srgb_in[yc + xp]);
        let l02 = unpack_luma(srgb_in[yp + xm]);
        let l12 = unpack_luma(srgb_in[yp + sx]);
        let l22 = unpack_luma(srgb_in[yp + xp]);
        let blur = (
            l00 + 2.0 * l10 + l20 +
            2.0 * l01 + 4.0 * lc + 2.0 * l21 +
            l02 + 2.0 * l12 + l22
        ) * (1.0 / 16.0);

        let hp = lc - blur;
        let mag = abs(hp);
        if mag > p.sharp.y {
            let min_l = min(min(min(l00, l10), min(l20, l01)), min(min(lc, l21), min(min(l02, l12), l22)));
            let max_l = max(max(max(l00, l10), max(l20, l01)), max(max(lc, l21), max(max(l02, l12), l22)));
            let cored = sign(hp) * (mag - p.sharp.y);
            let raw_d = clamp(cored * p.sharp.x, -p.sharp.z, p.sharp.z);
            let target_l = clamp(lc + raw_d, max(min_l - 0.015, 0.0), min(max_l + 0.015, 1.0));
            let delta = (target_l - lc) * 255.0;
            let r = u32(clamp(floor(f32(center_px & 0xffu) + delta + 0.5), 0.0, 255.0));
            let g = u32(clamp(floor(f32((center_px >> 8u) & 0xffu) + delta + 0.5), 0.0, 255.0));
            let b = u32(clamp(floor(f32((center_px >> 16u) & 0xffu) + delta + 0.5), 0.0, 255.0));
            out_px = r | (g << 8u) | (b << 16u) | 0xff000000u;
        }
    }

    out_rgba[gid.y * crop_w + gid.x] = out_px;
}
"#;
