// Vulkan compute video ISP for braun: the middle of a raw Bayer frame
// (MIPI RAW10 or RAW12, or MediaTek 16-bit words), one 2x2 cell a pixel, in the preview's colour (lens shading, white
// balance, digital gain lift, clipped-light rolloff, CCM + look, tone LUT),
// written as NV12 (BT.709, limited range) straight into the encoder's input
// buffer. Unturned: the file says how to show it.
//
// One invocation makes 4x2 pixels: two words of Y and one of UV.

struct Params {
    // [out_width, out_height, raw_stride, flags]
    // flags: bit 1 = is_mtk, bit 2 = has_shading, bit 3 = is_raw12
    dims0: vec4<u32>,
    // [first_x, first_y, cells_x, cells_y]
    dims1: vec4<u32>,
    // [y_stride, uv_offset, 0, 0] in bytes
    dims2: vec4<u32>,
    // Bayer cell offsets for [R, G1, G2, B]
    cell_dx: vec4<u32>,
    cell_dy: vec4<u32>,
    // [black, scale, clip, knee] in the frame's codes; clip - knee is the
    // ramp over which a clipping cell goes to white.
    levels: vec4<f32>,
    // [wb_r, wb_g, wb_b, digital]
    wb_dig: vec4<f32>,
    ccm0: vec4<f32>,
    ccm1: vec4<f32>,
    ccm2: vec4<f32>,
    // 17x13 = 221 lens shading nodes [r, g, b, 0]
    shading: array<vec4<f32>, 221>,
}

@group(0) @binding(0) var<storage, read> raw_words: array<u32>;
@group(0) @binding(1) var<storage, read_write> out_words: array<u32>;
@group(0) @binding(2) var<storage, read> tone_lut: array<u32>;
@group(0) @binding(3) var<uniform> params: Params;

const SHADING_COLS: u32 = 17u;
const SHADING_ROWS: u32 = 13u;
const NEUTRAL_FROM: f32 = 0.2;
const NEUTRAL_TO: f32 = 0.4;
const TONE_RANGE: f32 = 4.0;
const TONE_BIT_BASE: u32 = 0x39000000u;
const TONE_BIT_SHIFT: u32 = 16u;

fn read_byte(off: u32) -> u32 {
    return (raw_words[off >> 2u] >> ((off & 3u) * 8u)) & 0xffu;
}

fn read_sample_qcom(row_off: u32, x: u32) -> f32 {
    let group = row_off + (x >> 2u) * 5u;
    let sub = x & 3u;
    let hi = read_byte(group + sub);
    let lo = (read_byte(group + 4u) >> (sub * 2u)) & 3u;
    return f32((hi << 2u) | lo);
}

fn read_sample_raw12(row_off: u32, x: u32) -> f32 {
    let group = row_off + (x >> 1u) * 3u;
    let sub = x & 1u;
    let hi = read_byte(group + sub);
    let lo = (read_byte(group + 2u) >> (sub * 4u)) & 15u;
    return f32((hi << 4u) | lo);
}

fn read_sample_mtk(row_off: u32, x: u32) -> f32 {
    let word = raw_words[(row_off + x * 2u) >> 2u];
    let half = (word >> ((x & 1u) * 16u)) & 0xffffu;
    return f32(min(half >> 4u, 1023u));
}

fn sample(row0: u32, row1: u32, left: u32, dx: u32, dy: u32, flags: u32) -> f32 {
    let row = select(row0, row1, dy != 0u);
    if (flags & 2u) != 0u {
        return read_sample_mtk(row, left + dx);
    }
    if (flags & 8u) != 0u {
        return read_sample_raw12(row, left + dx);
    }
    return read_sample_qcom(row, left + dx);
}

fn shading_at(cell_x: u32, cell_y: u32, cells_x: u32, cells_y: u32) -> vec3<f32> {
    let u = (f32(cell_x) + 0.5) / f32(cells_x) * f32(SHADING_COLS - 1u);
    let v = (f32(cell_y) + 0.5) / f32(cells_y) * f32(SHADING_ROWS - 1u);
    let lx = min(u32(u), SHADING_COLS - 2u);
    let ty = min(u32(v), SHADING_ROWS - 2u);
    let fx = u - f32(lx);
    let fy = v - f32(ty);
    let i00 = ty * SHADING_COLS + lx;
    let top = mix(params.shading[i00].xyz, params.shading[i00 + 1u].xyz, fx);
    let bot = mix(
        params.shading[i00 + SHADING_COLS].xyz,
        params.shading[i00 + SHADING_COLS + 1u].xyz,
        fx,
    );
    return mix(top, bot, fy);
}

fn lift_rgb(v: vec3<f32>, digital: f32) -> vec3<f32> {
    return v * digital / (vec3<f32>(1.0) + (digital - 1.0) * max(v, vec3<f32>(0.0)));
}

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

// The display colour of cell (cell_x, cell_y), sRGB 0..255.
fn cell_rgb(cell_x: u32, cell_y: u32) -> vec3<i32> {
    let stride = params.dims0.z;
    let flags = params.dims0.w;
    let has_shading = (flags & 4u) != 0u;
    let left = cell_x * 2u;
    let row0 = cell_y * 2u * stride;
    let row1 = row0 + stride;
    let r0 = sample(row0, row1, left, params.cell_dx.x, params.cell_dy.x, flags);
    let g1 = sample(row0, row1, left, params.cell_dx.y, params.cell_dy.y, flags);
    let g2 = sample(row0, row1, left, params.cell_dx.z, params.cell_dy.z, flags);
    let b0 = sample(row0, row1, left, params.cell_dx.w, params.cell_dy.w, flags);
    let brightest = max(max(r0, g1), max(g2, b0));

    let black = params.levels.x;
    let scale = params.levels.y;
    let clip = params.levels.z;
    let knee = params.levels.w;
    var shade = vec3<f32>(1.0);
    if has_shading {
        shade = shading_at(cell_x, cell_y, params.dims1.z, params.dims1.w);
    }
    let r = max(r0 - black, 0.0) * scale * shade.x;
    let g = max((g1 + g2) * 0.5 - black, 0.0) * scale * shade.y;
    let b = max(b0 - black, 0.0) * scale * shade.z;
    var rgb = lift_rgb(vec3<f32>(r, g, b) * params.wb_dig.xyz, params.wb_dig.w);

    if brightest > knee {
        let clipping = clamp((brightest - knee) / (clip - knee), 0.0, 1.0);
        let cr = r0 >= knee;
        let cg = g1 >= knee || g2 >= knee;
        let cb = b0 >= knee;
        var held = 0.0;
        if !cr { held = max(held, rgb.x); }
        if !cg { held = max(held, rgb.y); }
        if !cb { held = max(held, rgb.z); }
        if cr { rgb.x = max(rgb.x, held); }
        if cg { rgb.y = max(rgb.y, held); }
        if cb { rgb.z = max(rgb.z, held); }
        let strongest = max(max(rgb.x, rgb.y), rgb.z);
        let weakest = min(min(rgb.x, rgb.y), rgb.z);
        let grey = clamp((weakest / max(strongest, 1e-6) - NEUTRAL_FROM) / (NEUTRAL_TO - NEUTRAL_FROM), 0.0, 1.0);
        let white = clipping * grey * grey * (3.0 - 2.0 * grey);
        rgb = rgb + (vec3<f32>(TONE_RANGE) - rgb) * white;
    }

    return vec3<i32>(
        i32(tone_lookup(dot(params.ccm0.xyz, rgb))),
        i32(tone_lookup(dot(params.ccm1.xyz, rgb))),
        i32(tone_lookup(dot(params.ccm2.xyz, rgb))),
    );
}

fn luma(c: vec3<i32>) -> u32 {
    return u32(((47 * c.x + 157 * c.y + 16 * c.z + 128) >> 8u) + 16);
}

@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let out_width = params.dims0.x;
    let out_height = params.dims0.y;
    if gid.x * 4u >= out_width || gid.y * 2u >= out_height {
        return;
    }
    let x0 = gid.x * 4u;
    let y0 = gid.y * 2u;
    let first_x = params.dims1.x + x0;
    let first_y = params.dims1.y + y0;
    let y_stride = params.dims2.x;
    let uv_offset = params.dims2.y;

    var words = array<u32, 2>(0u, 0u);
    var chroma = array<vec3<i32>, 2>(vec3<i32>(0), vec3<i32>(0));
    for (var j = 0u; j < 2u; j = j + 1u) {
        for (var i = 0u; i < 4u; i = i + 1u) {
            let c = cell_rgb(first_x + i, first_y + j);
            words[j] = words[j] | (luma(c) << (8u * i));
            chroma[i >> 1u] = chroma[i >> 1u] + c;
        }
    }
    out_words[((y0 * y_stride) + x0) >> 2u] = words[0];
    out_words[(((y0 + 1u) * y_stride) + x0) >> 2u] = words[1];

    var uv = 0u;
    for (var k = 0u; k < 2u; k = k + 1u) {
        let c = chroma[k] / vec3<i32>(4);
        let u = u32(((-26 * c.x - 87 * c.y + 112 * c.z + 128) >> 8u) + 128);
        let v = u32(((112 * c.x - 102 * c.y - 10 * c.z + 128) >> 8u) + 128);
        uv = uv | (u << (16u * k)) | (v << (16u * k + 8u));
    }
    out_words[(uv_offset + gid.y * y_stride + x0) >> 2u] = uv;
}
