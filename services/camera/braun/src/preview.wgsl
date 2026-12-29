// Vulkan compute preview ISP for braun: reads raw 10-bit Bayer frames
// (Qualcomm packed MIPI RAW10 or MediaTek unpacked 16-bit LE S*14 >> 4),
// applies lens shading, white balance, digital gain lift, clipped-light
// highlight rolloff, CCM + look, filmic tone LUT, rotation/mirror, and
// gathers AE/AWB statistics in a single pass.

struct Params {
    // [width, height, out_width, out_height]
    dims0: vec4<u32>,
    // [stride, first_x, first_y, step]
    dims1: vec4<u32>,
    // [cells_x, cells_y, rotation, flags]
    // flags: bit 0 = mirror, bit 1 = is_mtk, bit 2 = has_shading, bit 3 = centre meter
    dims2: vec4<u32>,
    // Bayer cell offsets for [R, G1, G2, B]
    cell_dx: vec4<u32>,
    cell_dy: vec4<u32>,
    // [black, scale, clip, knee]
    levels: vec4<f32>,
    // [wb_r, wb_g, wb_b, digital]
    wb_dig: vec4<f32>,
    // 3x3 colour correction matrix (rows)
    ccm0: vec4<f32>,
    ccm1: vec4<f32>,
    ccm2: vec4<f32>,
    // 17x13 = 221 lens shading nodes [r, g, b, 0]
    shading: array<vec4<f32>, 221>,
    // [lift and levels on, black, white, 0]
    tone: vec4<f32>,
    // 48x36 local tone gains, four a slot
    lift: array<vec4<f32>, 432>,
}

@group(0) @binding(0) var<storage, read> raw_words: array<u32>;
@group(0) @binding(1) var<storage, read_write> out_bgra: array<u32>;
// stats layout (1281 u32s):
//   [0..256]: 256-bin highlight histogram
//   [256..1024]: 16x12 zones, 4 u32s each: [r_q16, g_q16, b_q16, count]
//   [1024]: total luminance scaled by 512
//   [1025..1281]: optional centre luminance histogram
//   [1281..3009]: 48x36 local tone light sums, x 65536, before the lift
//   [3009..4737]: their sample counts
//   [4737..4993]: toned luma code histogram, before the levels
@group(0) @binding(2) var<storage, read_write> stats: array<atomic<u32>>;
@group(0) @binding(3) var<storage, read> tone_lut: array<u32>;
@group(0) @binding(4) var<uniform> params: Params;

// 16x16 transpose tile (+1 padding column avoids bank conflicts).
var<workgroup> tile: array<u32, 272>;

const ZONES_X: u32 = 16u;
const ZONES_Y: u32 = 12u;
const SHADING_COLS: u32 = 17u;
const SHADING_ROWS: u32 = 13u;
const CLIP_RAMP: f32 = 120.0;
const NEUTRAL_FROM: f32 = 0.2;
const NEUTRAL_TO: f32 = 0.4;
const TONE_RANGE: f32 = 4.0;
const TONE_BIT_BASE: u32 = 0x39000000u;
const TONE_BIT_SHIFT: u32 = 16u;
const LIFT_X: u32 = 48u;
const LIFT_Y: u32 = 36u;
const LIFT_OFFSET: u32 = 1281u;
const LEVELS_OFFSET: u32 = 4737u;

fn lift_node(i: u32, j: u32) -> f32 {
    let n = j * LIFT_X + i;
    return params.lift[n / 4u][n % 4u];
}

// The local tone gain at preview pixel (x, y), bilinear between block
// centres, as the photo's.
fn lift_at(x: u32, y: u32, width: u32, height: u32) -> f32 {
    let fx = clamp((f32(x) + 0.5) * f32(LIFT_X) / f32(width) - 0.5, 0.0, f32(LIFT_X - 1u));
    let fy = clamp((f32(y) + 0.5) * f32(LIFT_Y) / f32(height) - 0.5, 0.0, f32(LIFT_Y - 1u));
    let x0 = u32(fx);
    let y0 = u32(fy);
    let x1 = min(x0 + 1u, LIFT_X - 1u);
    let y1 = min(y0 + 1u, LIFT_Y - 1u);
    let tx = fx - f32(x0);
    let ty = fy - f32(y0);
    let top = mix(lift_node(x0, y0), lift_node(x1, y0), tx);
    let bottom = mix(lift_node(x0, y1), lift_node(x1, y1), tx);
    return mix(top, bottom, ty);
}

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

fn pick4(p00: f32, p10: f32, p01: f32, p11: f32, dx: u32, dy: u32) -> f32 {
    let top = select(p00, p10, dx != 0u);
    let bot = select(p01, p11, dx != 0u);
    return select(top, bot, dy != 0u);
}

fn shading_at(cell_x: u32, cell_y: u32, cells_x: u32, cells_y: u32) -> vec3<f32> {
    let u = (f32(cell_x) + 0.5) / f32(cells_x) * f32(SHADING_COLS - 1u);
    let v = (f32(cell_y) + 0.5) / f32(cells_y) * f32(SHADING_ROWS - 1u);
    let lx = min(u32(u), SHADING_COLS - 2u);
    let ty = min(u32(v), SHADING_ROWS - 2u);
    let fx = u - f32(lx);
    let fy = v - f32(ty);
    let i00 = ty * SHADING_COLS + lx;
    let i10 = i00 + 1u;
    let i01 = i00 + SHADING_COLS;
    let i11 = i01 + 1u;
    let top = mix(params.shading[i00].xyz, params.shading[i10].xyz, fx);
    let bot = mix(params.shading[i01].xyz, params.shading[i11].xyz, fx);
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

// One Bayer cell as [R, G1, G2, B].
fn read_cell(cell_x: u32, cell_y: u32, stride: u32, is_mtk: bool) -> vec4<f32> {
    let left = cell_x * 2u;
    let top = cell_y * 2u;
    let row0 = top * stride;
    let row1 = (top + 1u) * stride;
    if is_mtk {
        let w0 = raw_words[(row0 + left * 2u) >> 2u];
        let w1 = raw_words[(row1 + left * 2u) >> 2u];
        let p00 = f32(min((w0 & 0xffffu) >> 4u, 1023u));
        let p10 = f32(min((w0 >> 20u), 1023u));
        let p01 = f32(min((w1 & 0xffffu) >> 4u, 1023u));
        let p11 = f32(min((w1 >> 20u), 1023u));
        return vec4<f32>(
            pick4(p00, p10, p01, p11, params.cell_dx.x, params.cell_dy.x),
            pick4(p00, p10, p01, p11, params.cell_dx.y, params.cell_dy.y),
            pick4(p00, p10, p01, p11, params.cell_dx.z, params.cell_dy.z),
            pick4(p00, p10, p01, p11, params.cell_dx.w, params.cell_dy.w),
        );
    }
    let r_row = select(row0, row1, params.cell_dy.x != 0u);
    let g1_row = select(row0, row1, params.cell_dy.y != 0u);
    let g2_row = select(row0, row1, params.cell_dy.z != 0u);
    let b_row = select(row0, row1, params.cell_dy.w != 0u);
    return vec4<f32>(
        read_sample_qcom(r_row, left + params.cell_dx.x),
        read_sample_qcom(g1_row, left + params.cell_dx.y),
        read_sample_qcom(g2_row, left + params.cell_dx.z),
        read_sample_qcom(b_row, left + params.cell_dx.w),
    );
}

// Dispatched in input (x, y) 16x16 tiles so raw reads are always coalesced
// along sensor rows; 90/270-degree rotations transpose through shared memory
// so output BGRA writes are also contiguous cache lines.
@compute @workgroup_size(16, 16, 1)
fn main(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let width = params.dims0.x;
    let height = params.dims0.y;
    let out_width = params.dims0.z;
    let rotation = params.dims2.z;
    let flags = params.dims2.w;
    let mirror = (flags & 1u) != 0u;
    let is_mtk = (flags & 2u) != 0u;
    let has_shading = (flags & 4u) != 0u;

    let x = wid.x * 16u + lid.x;
    let y = wid.y * 16u + lid.y;
    var pixel: u32 = 0xff000000u;

    if x < width && y < height {
        let stride = params.dims1.x;
        let first_x = params.dims1.y;
        let first_y = params.dims1.z;
        let step = params.dims1.w;
        let cells_x = params.dims2.x;
        let cells_y = params.dims2.y;

        let cell_x = first_x + x * step;
        let cell_y = first_y + y * step;
        // Average every cell of the step x step block the output pixel
        // covers, as binning would: one cell in step^2 keeps all of each
        // cell's noise. Clipping is judged on the block's brightest values,
        // so a clipped cell still rolls off.
        var sum = vec4<f32>(0.0);
        var peak = vec4<f32>(0.0);
        for (var j = 0u; j < step; j = j + 1u) {
            for (var i = 0u; i < step; i = i + 1u) {
                let c = read_cell(cell_x + i, cell_y + j, stride, is_mtk);
                sum = sum + c;
                peak = max(peak, c);
            }
        }
        let avg = sum / f32(step * step);
        let r0 = avg.x;
        let g1 = avg.y;
        let g2 = avg.z;
        let b0 = avg.w;
        let brightest = max(max(r0, g1), max(g2, b0));
        let peakest = max(max(peak.x, peak.y), max(peak.z, peak.w));

        let black = params.levels.x;
        let scale = params.levels.y;
        let clip = params.levels.z;
        let knee = params.levels.w;

        var shade = vec3<f32>(1.0);
        if has_shading {
            shade = shading_at(cell_x, cell_y, cells_x, cells_y);
        }

        let r = max(r0 - black, 0.0) * scale * shade.x;
        let g = max((g1 + g2) * 0.5 - black, 0.0) * scale * shade.y;
        let b = max(b0 - black, 0.0) * scale * shade.z;

        let wb = params.wb_dig.xyz;
        let digital = params.wb_dig.w;
        let balanced = vec3<f32>(r, g, b) * wb;
        // Statistics and the local tone's light see the frame before the
        // local tone, so exposure does not chase it.
        let unlifted = lift_rgb(balanced, digital);
        let tone_on = params.tone.x > 0.5;
        var rgb = unlifted;
        if tone_on {
            rgb = lift_rgb(balanced * lift_at(x, y, width, height), digital);
        }
        let sampled = ((x & 3u) == 0u) && ((y & 3u) == 0u);

        // Sample AE/AWB statistics on a 4x4 grid (~15k-32k cells per frame).
        if sampled {
            let light = (balanced.x + 2.0 * balanced.y + balanced.z) / 4.0;
            let cell = (y * LIFT_Y / height) * LIFT_X + x * LIFT_X / width;
            atomicAdd(&stats[LIFT_OFFSET + cell], u32(clamp(light, 0.0, 16.0) * 65536.0 + 0.5));
            atomicAdd(&stats[LIFT_OFFSET + LIFT_X * LIFT_Y + cell], 1u);
            let luma = 0.2126 * unlifted.x + 0.7152 * unlifted.y + 0.0722 * unlifted.z;
            atomicAdd(&stats[1024u], u32(clamp(luma, 0.0, TONE_RANGE) * 512.0 + 0.5));
            if (flags & 8u) != 0u && x >= width / 4u && x < width - width / 4u && y >= height / 4u && y < height - height / 4u {
                let bin = u32(clamp(luma, 0.0, 1.0) * 255.0 + 0.5);
                atomicAdd(&stats[1025u + bin], 1u);
            }
            let hbin = min(u32(max(brightest - black, 0.0) * scale * 255.0), 255u);
            atomicAdd(&stats[hbin], 1u);
            if peakest < clip {
                let zx = x * ZONES_X / width;
                let zy = y * ZONES_Y / height;
                let base = 256u + (zy * ZONES_X + zx) * 4u;
                atomicAdd(&stats[base + 0u], u32(r * 65536.0 + 0.5));
                atomicAdd(&stats[base + 1u], u32(g * 65536.0 + 0.5));
                atomicAdd(&stats[base + 2u], u32(b * 65536.0 + 0.5));
                atomicAdd(&stats[base + 3u], 1u);
            }
        }

        if peakest > knee {
            let clipping = clamp((peakest - knee) / CLIP_RAMP, 0.0, 1.0);
            let cr = peak.x >= knee;
            let cg = peak.y >= knee || peak.z >= knee;
            let cb = peak.w >= knee;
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

        let cr_out = dot(params.ccm0.xyz, rgb);
        let cg_out = dot(params.ccm1.xyz, rgb);
        let cb_out = dot(params.ccm2.xyz, rgb);
        var red = tone_lookup(cr_out);
        var green = tone_lookup(cg_out);
        var blue = tone_lookup(cb_out);
        if tone_on {
            // The photo's black and white anchor, on luma, from the last
            // frame's histogram.
            let code = (red + 2u * green + blue + 2u) / 4u;
            if sampled {
                atomicAdd(&stats[LEVELS_OFFSET + code], 1u);
            }
            if code > 0u {
                let luma = f32(code);
                let white = params.tone.z;
                let fade = max(1.0 - luma / white, 0.0);
                let shown = (luma - params.tone.y * fade * fade) * 255.0 / white;
                let ratio = shown / luma;
                red = u32(clamp(round(f32(red) * ratio), 0.0, 255.0));
                green = u32(clamp(round(f32(green) * ratio), 0.0, 255.0));
                blue = u32(clamp(round(f32(blue) * ratio), 0.0, 255.0));
            }
        }

        pixel = (0xffu << 24u) | (red << 16u) | (green << 8u) | blue;
    }

    if rotation == 90u || rotation == 270u {
        tile[lid.y * 17u + lid.x] = pixel;
        workgroupBarrier();
        let tx = wid.x * 16u + lid.y;
        let ty = wid.y * 16u + lid.x;
        if tx < width && ty < height {
            var ox = select(ty, height - 1u - ty, rotation == 90u);
            let oy = select(width - 1u - tx, tx, rotation == 90u);
            if mirror {
                ox = out_width - 1u - ox;
            }
            out_bgra[oy * out_width + ox] = tile[lid.x * 17u + lid.y];
        }
    } else if x < width && y < height {
        var ox = select(x, width - 1u - x, rotation == 180u);
        let oy = select(y, height - 1u - y, rotation == 180u);
        if mirror {
            ox = out_width - 1u - ox;
        }
        out_bgra[oy * out_width + ox] = pixel;
    }
}
