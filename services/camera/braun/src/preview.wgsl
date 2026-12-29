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
    // flags: bit 0 = mirror, bit 1 = is_mtk, bit 2 = has_shading,
    //        bit 3 = centre meter, bit 4 = refine (denoise/CAS/shadow floor),
    //        bit 5 = photo-parity display lift + temporal LTM
    dims2: vec4<u32>,
    // Bayer cell offsets for [R, G1, G2, B]
    cell_dx: vec4<u32>,
    cell_dy: vec4<u32>,
    // [black, scale, clip, knee]
    levels: vec4<f32>,
    // [wb_r, wb_g, wb_b, digital]
    wb_dig: vec4<f32>,
    // 3x3 colour correction matrix (rows); .w lanes pack preview refine
    // [chroma_blend, luma_blend, sigma_chroma] when flags bit 4 is set.
    ccm0: vec4<f32>,
    ccm1: vec4<f32>,
    ccm2: vec4<f32>,
    // [shadow_chroma_floor, sharpen_amount, ltm_shadow_lift, ltm_hi_pull]
    refine_ltm: vec4<f32>,
    // 17x13 = 221 lens shading nodes [r, g, b, 0]
    shading: array<vec4<f32>, 221>,
    // 16x12 = 192 temporal preview LTM log2-luminance nodes packed 4 per vec4
    ltm_base: array<vec4<f32>, 48>,
}

@group(0) @binding(0) var<storage, read> raw_words: array<u32>;
@group(0) @binding(1) var<storage, read_write> out_bgra: array<u32>;
// stats layout (1281 u32s):
//   [0..256]: 256-bin highlight histogram
//   [256..1024]: 16x12 zones, 4 u32s each: [r_q16, g_q16, b_q16, count]
//   [1024]: total luminance scaled by 512
//   [1025..1281]: optional centre luminance histogram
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

fn display_lift_rgb(v: vec3<f32>, digital: f32) -> vec3<f32> {
    if digital <= 1.0 {
        return v * digital;
    }
    let l = max(v, vec3<f32>(0.0));
    let k = max(digital / 2.40 - 1.0, 0.0);
    return (l * digital) / (vec3<f32>(1.0) + k * l);
}

fn ltm_grid_at(idx: u32) -> f32 {
    let v = params.ltm_base[idx >> 2u];
    let lane = idx & 3u;
    if lane == 0u {
        return v.x;
    } else if lane == 1u {
        return v.y;
    } else if lane == 2u {
        return v.z;
    }
    return v.w;
}

fn preview_ltm_gain(x: u32, y: u32, width: u32, height: u32, lum: f32) -> f32 {
    let sh_lift = params.refine_ltm.z;
    let hi_pull = params.refine_ltm.w;
    if sh_lift <= 0.01 && hi_pull <= 0.01 {
        return 1.0;
    }
    let u = clamp((f32(x) + 0.5) / f32(max(width, 1u)) * f32(ZONES_X - 1u), 0.0, f32(ZONES_X - 1u));
    let v = clamp((f32(y) + 0.5) / f32(max(height, 1u)) * f32(ZONES_Y - 1u), 0.0, f32(ZONES_Y - 1u));
    let lx = min(u32(u), ZONES_X - 2u);
    let ty = min(u32(v), ZONES_Y - 2u);
    let fx = u - f32(lx);
    let fy = v - f32(ty);
    let i00 = ty * ZONES_X + lx;
    let top = mix(ltm_grid_at(i00), ltm_grid_at(i00 + 1u), fx);
    let bot = mix(ltm_grid_at(i00 + ZONES_X), ltm_grid_at(i00 + ZONES_X + 1u), fx);
    let base_grid = mix(top, bot, fy);

    let l_log = log2(max(lum, 1e-4));
    let diff = l_log - base_grid;
    let edge_a = (diff * diff) / (diff * diff + 0.55);
    let base_l = base_grid + diff * (edge_a * 0.55);

    let s = max(-1.5 - base_l, 0.0);
    let lift_s = sh_lift * (1.0 - exp(-s / 2.2)) * (s / (s + 0.8));
    let h = max(base_l + 0.4, 0.0);
    let pull_s = hi_pull * h * (h / (h + 1.2));
    return exp2(clamp(lift_s - pull_s, -1.6, 1.6));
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

fn bgra_to_ycocg(px: u32) -> vec3<f32> {
    let b = f32(px & 0xffu) * (1.0 / 255.0);
    let g = f32((px >> 8u) & 0xffu) * (1.0 / 255.0);
    let r = f32((px >> 16u) & 0xffu) * (1.0 / 255.0);
    let y = 0.25 * r + 0.5 * g + 0.25 * b;
    let co = r - b;
    let cg = g - 0.5 * (r + b);
    return vec3<f32>(y, co, cg);
}

fn ycocg_to_bgra(yc: vec3<f32>) -> u32 {
    let t = yc.x - 0.5 * yc.z;
    let r = u32(clamp(floor((t + 0.5 * yc.y) * 255.0 + 0.5), 0.0, 255.0));
    let g = u32(clamp(floor((yc.x + 0.5 * yc.z) * 255.0 + 0.5), 0.0, 255.0));
    let b = u32(clamp(floor((t - 0.5 * yc.y) * 255.0 + 0.5), 0.0, 255.0));
    return (0xffu << 24u) | (r << 16u) | (g << 8u) | b;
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
        let wb_rgb = vec3<f32>(r, g, b) * wb;
        let ae_rgb = lift_rgb(wb_rgb, digital);
        var rgb = ae_rgb;
        if (flags & 32u) != 0u {
            rgb = display_lift_rgb(wb_rgb, digital);
        }

        // Sample AE/AWB statistics on a 4x4 grid (~15k-32k cells per frame).
        if ((x & 3u) == 0u) && ((y & 3u) == 0u) {
            let luma = 0.2126 * ae_rgb.x + 0.7152 * ae_rgb.y + 0.0722 * ae_rgb.z;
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

        if (flags & 32u) != 0u {
            let disp_luma = 0.2126 * rgb.x + 0.7152 * rgb.y + 0.0722 * rgb.z;
            rgb = rgb * preview_ltm_gain(x, y, width, height, disp_luma);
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
        let red = tone_lookup(cr_out);
        let green = tone_lookup(cg_out);
        let blue = tone_lookup(cb_out);

        pixel = (0xffu << 24u) | (red << 16u) | (green << 8u) | blue;
    }

    // Single-pass 3x3 edge-preserving YCoCg bilateral denoise, shadow chroma
    // floor attenuation, and low-ISO overshoot-clamped CAS sharpening in
    // workgroup shared memory (zero extra global reads).
    if (flags & 16u) != 0u {
        tile[lid.y * 17u + lid.x] = pixel;
        workgroupBarrier();
        if x < width && y < height {
            let max_lx = min(15u, width - 1u - wid.x * 16u);
            let max_ly = min(15u, height - 1u - wid.y * 16u);
            let c_yc = bgra_to_ycocg(pixel);
            let sc = max(params.ccm2.w, 0.02);
            let sy = sc * 0.48;
            let inv_2sc2 = 0.5 / (sc * sc);
            let inv_2sy2 = 0.5 / (sy * sy);
            let inv_2syg2 = 0.5 / ((sc * 1.1) * (sc * 1.1));
            var sum_y = 0.0;
            var sum_wy = 0.0;
            var sum_co = 0.0;
            var sum_cg = 0.0;
            var sum_wc = 0.0;
            var blur_y = 0.0;
            var min_y = c_yc.x;
            var max_y = c_yc.x;
            for (var ky = -1; ky <= 1; ky = ky + 1) {
                let ly = u32(clamp(i32(lid.y) + ky, 0, i32(max_ly)));
                let wy_s = select(0.5, 1.0, ky == 0);
                for (var kx = -1; kx <= 1; kx = kx + 1) {
                    let lx = u32(clamp(i32(lid.x) + kx, 0, i32(max_lx)));
                    let sw = wy_s * select(0.5, 1.0, kx == 0);
                    let n_yc = bgra_to_ycocg(tile[ly * 17u + lx]);
                    blur_y = blur_y + n_yc.x * sw;
                    min_y = min(min_y, n_yc.x);
                    max_y = max(max_y, n_yc.x);
                    let dy = n_yc.x - c_yc.x;
                    let dco = n_yc.y - c_yc.y;
                    let dcg = n_yc.z - c_yc.z;
                    let dy2 = dy * dy;
                    let dc2 = dco * dco + dcg * dcg;
                    let wc = sw * exp(-(dy2 * inv_2syg2 + dc2 * inv_2sc2));
                    let wy = sw * exp(-(dy2 * inv_2sy2));
                    sum_co = sum_co + n_yc.y * wc;
                    sum_cg = sum_cg + n_yc.z * wc;
                    sum_wc = sum_wc + wc;
                    sum_y = sum_y + n_yc.x * wy;
                    sum_wy = sum_wy + wy;
                }
            }
            var out_y = mix(c_yc.x, sum_y / max(sum_wy, 1e-6), params.ccm1.w);
            let sharpen_amt = params.refine_ltm.y;
            if sharpen_amt > 0.01 {
                let hp = out_y - blur_y * 0.25;
                let mag = abs(hp);
                if mag > 0.014 {
                    let cored = sign(hp) * (mag - 0.014);
                    out_y = clamp(out_y + cored * sharpen_amt, max(min_y - 0.02, 0.0), min(max_y + 0.02, 1.0));
                }
            }
            var out_co = mix(c_yc.y, sum_co / max(sum_wc, 1e-6), params.ccm0.w);
            var out_cg = mix(c_yc.z, sum_cg / max(sum_wc, 1e-6), params.ccm0.w);
            let shadow_floor = params.refine_ltm.x;
            if shadow_floor > 0.001 {
                let st = clamp(out_y / shadow_floor, 0.0, 1.0);
                let keep = 0.25 + 0.75 * (st * st * (3.0 - 2.0 * st));
                out_co = out_co * keep;
                out_cg = out_cg * keep;
            }
            pixel = ycocg_to_bgra(vec3<f32>(out_y, out_co, out_cg));
        }
        workgroupBarrier();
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
