//! The live part of the pipeline, on every frame: a small upright preview
//! straight from the raw samples, and the statistics auto exposure, white
//! balance and focus run on. Methods as in Phonewave's libcamera patches for
//! the main camera: exposure meters the mean at 18% grey and lets at most 4%
//! of the frame near clipping; white balance is the grey of the zones near
//! the illuminant locus, projected onto it, which also gives the colour
//! temperature the matrix is chosen by. Lens shading is undone first, by
//! the stock tuning's gain maps.

use crate::camera::{
    Camera, Colour, Pipeline, SHADING_COLUMNS, SHADING_NODES, SHADING_ROWS, place, turned,
};

/// Linear luminance auto exposure aims the mean at.
const TARGET_MEAN: f32 = 0.18;
/// At most this share of the frame may sit over `HIGHLIGHT`.
const HIGHLIGHT_SHARE: f32 = 0.04;
/// Top 0.5% highlight percentile used to detect small bright screens or lamps
/// that need a short HDR bracket even when the 96th percentile is dark.
const PEAK_HIGHLIGHT_SHARE: f32 = 0.005;
const HIGHLIGHT: f32 = 0.9;
/// Exposure changes by the square root of what the meter asks, at most
/// this factor a step, and not at all within the dead band.
const AE_STEP: f32 = 1.6;
const AE_DEAD_BAND: f32 = 1.08;
/// White balance zones.
pub const ZONES_X: usize = 16;
pub const ZONES_Y: usize = 12;
/// Smooth Gaussian width (in rg/bg distance) for AWB locus proximity weighting.
const LOCUS_SIGMA: f32 = 0.075;
/// Maximum distance from the illuminant locus considered for grey zones.
const LOCUS_BAND: f32 = 0.16;
/// A zone this dark (0 to 1, after black) says nothing about colour.
const ZONE_FLOOR: f32 = 4.0 / 1023.0;
/// A light cooler than this is shown neutral, as the RedMagic shows a cool
/// monitor scene; a warmer one is moved this much of the way toward it,
/// keeping a natural warm cast without turning white walls orange.
const SHOWN_CT: f32 = 5500.0;
const KEEP_WARM: f32 = 0.62;
/// Bounded partial correction for off-locus green/magenta (Duv) illuminant tint.
const TINT_STRENGTH: f32 = 0.50;
const TINT_MIN: f32 = 0.84;
const TINT_MAX: f32 = 1.18;
/// White balance follows its estimate this much each frame, in log space.
const AWB_SPEED: f32 = 0.25;
/// Raw codes below clipping over which a cell goes to white.
pub const CLIP_RAMP: f32 = 120.0;
/// A clipping cell is a light source, and goes to white, as its colour
/// nears grey: its weakest channel over its strongest, from the first to
/// the second. A saturated colour that clips (a lit blue wall) keeps it.
const NEUTRAL_FROM: f32 = 0.2;
const NEUTRAL_TO: f32 = 0.4;
/// Lens shading is undone fully, as the RedMagic does in a dim room, until
/// the scene is too dark for the sensor and digital gain takes over; then
/// less, to `SHADING_DIM` of its strength (as a power of the gains) at the
/// most digital gain, so the corners do not show the noise the gains lift:
/// the stock tuning dims it in low light to 0.6 and then 0.2.
const SHADING_DIM: f32 = 0.4;
/// The preview is at most about this wide, in source cells.
pub const PREVIEW_CELLS: usize = 1024;
/// The most digital gain auto exposure adds once time and analogue gain
/// are spent so handheld bursts can stay at fast shake-free shutter speeds.
const MAX_DIGITAL: f32 = 12.0;

/// How a frame is exposed: microseconds times analogue gain on the sensor,
/// and digital gain after it.
#[derive(Clone, Copy, Debug)]
pub struct Exposure {
    pub lines: u32,
    pub gain: f32,
    pub digital: f32,
}

/// The most software digital gain auto exposure may use. The IMX371 and
/// IMX376 drivers now default the sensor's digital gain to 1x, so allow
/// their AE more software lift to make up for the removed 4x sensor gain.
/// Other cameras keep the upstream maximum.
fn max_digital(camera: &Camera) -> f32 {
    match camera.model.as_str() {
        "imx371" | "imx376" => 64.0,
        _ => MAX_DIGITAL,
    }
}

impl Exposure {
    /// Microseconds x analogue gain x digital gain.
    pub fn total(&self, camera: &Camera) -> f32 {
        self.on_sensor(camera) * self.digital
    }

    /// Microseconds x analogue gain: what the sensor collects.
    pub fn on_sensor(&self, camera: &Camera) -> f32 {
        self.lines as f32 * camera.line_us * self.gain
    }

    /// The longest time first, then analogue gain, then digital gain, for
    /// `total` microseconds x gain, capped at `camera.max_lines`.
    pub fn of(total: f32, camera: &Camera) -> Self {
        Self::of_max_lines(total, camera.max_lines, camera)
    }

    /// Like [`Self::of`], allowing shutter times up to `max_lines` (e.g. when
    /// `V4L2_CID_VBLANK` is raised for long-exposure still bursts).
    pub fn of_max_lines(total: f32, max_lines: u32, camera: &Camera) -> Self {
        let cap_lines = max_lines.max(camera.min_lines);
        let longest = cap_lines as f32 * camera.line_us;
        let time = total.clamp(camera.min_lines as f32 * camera.line_us, longest);
        let step = camera.line_step;
        let lines =
            ((time / camera.line_us) as u32 / step * step).clamp(camera.min_lines, cap_lines);
        let gain = (total / (lines as f32 * camera.line_us)).clamp(1.0, camera.max_gain);
        // The gain the sensor will really apply.
        let gain = camera.applied_gain(gain);
        let digital = (total / (lines as f32 * camera.line_us * gain))
            .clamp(1.0, max_digital(camera));
        Self {
            lines,
            gain,
            digital,
        }
    }
}

/// Digital gain `digital` on scene light `light` (1 at clipping): shadows
/// and mid tones rise by it, and the light the sensor clipped stays where
/// it was, so lights keep their colour.
pub fn lift(light: f32, digital: f32) -> f32 {
    light * digital / (1.0 + (digital - 1.0) * light.max(0.0))
}

/// Photo-parity digital gain lift: linear gain `digital` in shadows/midtones,
/// rolling off smoothly toward `2.40` near sensor clipping so dim indoor scenes
/// reach natural brightness at fast handheld shutters while preserving highlight
/// headroom below `TONE_RANGE`.
#[inline]
pub fn display_lift(light: f32, digital: f32) -> f32 {
    if digital <= 1.0 {
        return light * digital;
    }
    let l = light.max(0.0);
    let cap = 2.40f32;
    let k = (digital / cap - 1.0).max(0.0);
    (l * digital) / (1.0 + k * l)
}

/// White balance and colour: gains on raw R and B (G is 1) and the matrix
/// after them, for a light of `light` kelvin shown as `ct` kelvin.
#[derive(Clone, Copy, Debug)]
pub struct Rendering {
    pub processing: crate::profile::Processing,
    pub wb: [f32; 3],
    pub ccm: [f32; 9],
    /// The light white balance measured.
    pub light: f32,
    /// The light the gains and matrix are for: `light`, or for a warm
    /// light, `light` moved toward `SHOWN_CT`, so it stays a little warm.
    pub ct: f32,
    /// Smoothed orthogonal green/magenta tint multiplier on R and B gains.
    pub tint: f32,
    /// Lens shading gains for `light` at the exposure's digital gain, red,
    /// green and blue, on the grid of `Shading`.
    pub shading: [[f32; 3]; SHADING_NODES],
    /// Enables photo-parity live preview rendering (photo lift, temporal LTM,
    /// ISO-adaptive bilateral denoise + shadow chroma floor + low-ISO CAS).
    pub preview_enhance: bool,
    /// Temporally smoothed 16x12 base log2-luminance map derived from the
    /// previous frame's `Stats` zones for zero-extra-pass preview LTM.
    pub preview_ltm_base: [f32; ZONES_X * ZONES_Y],
    /// Temporally smoothed `[shadow_lift_stops, highlight_pull]` for preview LTM.
    pub preview_ltm_strength: [f32; 2],
    /// Whether `preview_ltm_base` has been seeded from at least one frame.
    pub preview_ltm_ready: bool,
}

impl Rendering {
    pub fn neutral(colour: &Colour) -> Self {
        let ct = SHOWN_CT;
        Self {
            wb: [2.0, 1.0, 1.6],
            ccm: look(ccm_at(colour, ct)),
            light: ct,
            ct,
            tint: 1.0,
            shading: shading_at(colour, ct, 1.0),
            processing: Default::default(),
            preview_enhance: true,
            preview_ltm_base: [-2.5; ZONES_X * ZONES_Y],
            preview_ltm_strength: [0.0, 0.0],
            preview_ltm_ready: false,
        }
    }
}

/// Updates the temporally smoothed 16x12 preview local tone map from the
/// previous frame's `Stats` zones (~20 us on CPU) so the single-pass live
/// preview closely tracks the still-photo guided-filter LTM at 30 fps.
pub fn update_preview_ltm(stats: &Stats, rendering: &mut Rendering, gain: f32, digital: f32) {
    let n = ZONES_X * ZONES_Y;
    if !rendering.preview_enhance || stats.zones.len() < n || stats.counts.len() < n {
        rendering.preview_ltm_strength = [0.0, 0.0];
        return;
    }
    let [wr, wg, wb] = rendering.wb;
    let clipped_log = display_lift(1.15, digital).max(1.0).log2();
    let mut raw_log = [0.0f32; ZONES_X * ZONES_Y];
    let mut sorted = Vec::with_capacity(n);
    for (slot, (&zone, &c)) in raw_log
        .iter_mut()
        .zip(stats.zones.iter().zip(&stats.counts))
    {
        let l_val = if c > 0 {
            let inv = 1.0 / c as f64;
            let r = display_lift((zone[0] * inv) as f32 * wr, digital);
            let g = display_lift((zone[1] * inv) as f32 * wg, digital);
            let b = display_lift((zone[2] * inv) as f32 * wb, digital);
            let lum = (0.2126 * r + 0.7152 * g + 0.0722 * b).max(1e-4);
            lum.log2().clamp(-10.0, 3.0)
        } else {
            clipped_log
        };
        *slot = l_val;
        sorted.push(l_val);
    }

    // 3x3 edge-preserving bilateral smooth over the 16x12 zone grid so strong
    // bright-window/dark-wall boundaries do not bleed across zones.
    let mut smoothed = [0.0f32; ZONES_X * ZONES_Y];
    let inv_2s2 = 0.5 / (1.5 * 1.5);
    for zy in 0..ZONES_Y {
        for zx in 0..ZONES_X {
            let c = raw_log[zy * ZONES_X + zx];
            let mut sum = 0.0f32;
            let mut wsum = 0.0f32;
            for dy in -1isize..=1 {
                let ny = (zy as isize + dy).clamp(0, ZONES_Y as isize - 1) as usize;
                let wy = if dy == 0 { 1.0f32 } else { 0.5 };
                for dx in -1isize..=1 {
                    let nx = (zx as isize + dx).clamp(0, ZONES_X as isize - 1) as usize;
                    let sw = wy * if dx == 0 { 1.0f32 } else { 0.5 };
                    let v = raw_log[ny * ZONES_X + nx];
                    let d = v - c;
                    let w = sw * (-(d * d) * inv_2s2).exp();
                    sum += v * w;
                    wsum += w;
                }
            }
            smoothed[zy * ZONES_X + zx] = sum / wsum.max(1e-6);
        }
    }

    sorted.sort_by(f32::total_cmp);
    let pct = |p: f32| -> f32 {
        let idx = ((sorted.len() - 1) as f32 * p).round() as usize;
        sorted[idx.min(sorted.len() - 1)]
    };
    let l05 = pct(0.05);
    let l50 = pct(0.50);
    let l99 = pct(0.99);
    let iso = (gain.max(1.0) * digital.max(1.0)).clamp(1.0, 128.0);
    // Keep preview LTM slightly gentler (~65%) than multi-frame still LTM so
    // single-frame live shadows stay clean while matching overall balance.
    let iso_atten = 1.0 / (1.0 + 0.14 * iso.sqrt());
    let shadow_gap = (-3.0 - l05).max(0.0) + (l50 - l05 - 2.5).max(0.0) * 0.45;
    let shadow_need = (shadow_gap / 3.0).clamp(0.0, 1.0);
    let hi_need = ((l99 - (-0.15)) / 2.0).clamp(0.0, 1.0);
    let target_shadow = 0.45 * shadow_need * iso_atten;
    let target_hi = 0.24 * hi_need;

    if !rendering.preview_ltm_ready {
        rendering.preview_ltm_base = smoothed;
        rendering.preview_ltm_strength = [target_shadow, target_hi];
        rendering.preview_ltm_ready = true;
    } else {
        const EMA: f32 = 0.28;
        for (dst, &src) in rendering.preview_ltm_base.iter_mut().zip(&smoothed) {
            *dst += (src - *dst) * EMA;
        }
        rendering.preview_ltm_strength[0] +=
            (target_shadow - rendering.preview_ltm_strength[0]) * EMA;
        rendering.preview_ltm_strength[1] += (target_hi - rendering.preview_ltm_strength[1]) * EMA;
    }
}

/// Bilinearly samples the 16x12 preview base log2-luminance grid at `(x, y)`
/// inside `width x height`, returning the per-pixel linear LTM gain factor.
#[inline]
fn preview_ltm_gain(
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    lum: f32,
    grid: &[f32; ZONES_X * ZONES_Y],
    strength: [f32; 2],
) -> f32 {
    if strength[0] <= 0.01 && strength[1] <= 0.01 {
        return 1.0;
    }
    let u = ((x as f32 + 0.5) / width.max(1) as f32 * (ZONES_X - 1) as f32)
        .clamp(0.0, (ZONES_X - 1) as f32);
    let v = ((y as f32 + 0.5) / height.max(1) as f32 * (ZONES_Y - 1) as f32)
        .clamp(0.0, (ZONES_Y - 1) as f32);
    let lx = (u as usize).min(ZONES_X - 2);
    let ty = (v as usize).min(ZONES_Y - 2);
    let fx = u - lx as f32;
    let fy = v - ty as f32;
    let i00 = ty * ZONES_X + lx;
    let top = grid[i00] + (grid[i00 + 1] - grid[i00]) * fx;
    let bot = grid[i00 + ZONES_X] + (grid[i00 + ZONES_X + 1] - grid[i00 + ZONES_X]) * fx;
    let base_grid = top + (bot - top) * fy;

    let l_log = lum.max(1e-4).log2();
    let diff = l_log - base_grid;
    let edge_a = (diff * diff) / (diff * diff + 0.55);
    let base_l = base_grid + diff * (edge_a * 0.55);

    let s = (-1.5 - base_l).max(0.0);
    let lift_s = strength[0] * (1.0 - (-s / 2.2).exp()) * (s / (s + 0.8));
    let h = (base_l + 0.4).max(0.0);
    let pull_s = strength[1] * h * (h / (h + 1.2));
    (lift_s - pull_s).clamp(-1.6, 1.6).exp2()
}

/// The lens shading gains of `colour` under a light of `light` kelvin at
/// digital gain `digital`: the tuned maps interpolated in mired, dimmed as
/// digital gain rises.
pub(crate) fn shading_at(colour: &Colour, light: f32, digital: f32) -> [[f32; 3]; SHADING_NODES] {
    let maps = &colour.shading;
    if maps.is_empty() {
        return [[1.0; 3]; SHADING_NODES];
    }
    let upper = maps
        .iter()
        .position(|map| map.ct >= light)
        .unwrap_or(maps.len() - 1)
        .max(1)
        .min(maps.len() - 1);
    let lower = upper.saturating_sub(1);
    let (a, b) = (&maps[lower], &maps[upper]);
    let t = if lower == upper {
        0.0
    } else {
        ((1e6 / light - 1e6 / a.ct) / (1e6 / b.ct - 1e6 / a.ct)).clamp(0.0, 1.0)
    };
    let dim = (digital.ln() / MAX_DIGITAL.ln()).clamp(0.0, 1.0);
    let strength = 1.0 - (1.0 - SHADING_DIM) * dim;
    std::array::from_fn(|node| {
        std::array::from_fn(|channel| {
            let gain =
                a.gains[channel][node] + (b.gains[channel][node] - a.gains[channel][node]) * t;
            gain.powf(strength)
        })
    })
}

/// Lens shading gains at any cell of a frame `cells_x` cells wide, by
/// bilinear interpolation of the grid: one row at a time.
pub struct Shader {
    /// Per cell across: the grid column on its left, and how far past it.
    columns: Vec<(usize, f32)>,
    row: [[f32; 3]; SHADING_COLUMNS],
}

impl Shader {
    pub fn new(cells_x: usize) -> Self {
        let columns = (0..cells_x)
            .map(|x| {
                let u = (x as f32 + 0.5) / cells_x as f32 * (SHADING_COLUMNS - 1) as f32;
                let left = (u as usize).min(SHADING_COLUMNS - 2);
                (left, u - left as f32)
            })
            .collect();
        Self {
            columns,
            row: [[1.0; 3]; SHADING_COLUMNS],
        }
    }

    /// Moves to cell row `y` of `cells_y`.
    pub fn row(&mut self, grid: &[[f32; 3]; SHADING_NODES], y: usize, cells_y: usize) {
        let v = (y as f32 + 0.5) / cells_y as f32 * (SHADING_ROWS - 1) as f32;
        let top = (v as usize).min(SHADING_ROWS - 2);
        let t = v - top as f32;
        for column in 0..SHADING_COLUMNS {
            let (a, b) = (
                grid[top * SHADING_COLUMNS + column],
                grid[(top + 1) * SHADING_COLUMNS + column],
            );
            self.row[column] =
                std::array::from_fn(|channel| a[channel] + (b[channel] - a[channel]) * t);
        }
    }

    /// The gains at cell `x` of the current row.
    pub fn at(&self, x: usize) -> [f32; 3] {
        let (left, t) = self.columns[x];
        let (a, b) = (self.row[left], self.row[left + 1]);
        std::array::from_fn(|channel| a[channel] + (b[channel] - a[channel]) * t)
    }
}

/// What one frame says about the scene.
pub struct Stats {
    /// Mean linear luminance, white balanced, after digital gain, 0 to 1.
    pub mean: f32,
    /// The 96th percentile of each cell's brightest channel, 0 to 1.
    pub high: f32,
    /// The 99.5th percentile of each cell's brightest channel, 0 to 1.
    pub peak_high: f32,
    /// Mean and 96th percentile of white-balanced light in the middle quarter.
    centre: Option<(f32, f32)>,
    /// Colour sums per zone over unclipped cells, and the cells.
    zones: Vec<[f64; 3]>,
    counts: Vec<u32>,
}

impl Stats {
    /// Normalized 16x12 spatial luminance signature (mean-normalized) for
    /// low-false-positive CAF scene-change detection.
    pub fn scene_signature(&self) -> Option<[f32; ZONES_X * ZONES_Y]> {
        let total_zones = ZONES_X * ZONES_Y;
        if self.zones.len() < total_zones || self.counts.len() < total_zones {
            return None;
        }
        let mut grid = [0.0f32; ZONES_X * ZONES_Y];
        let mut sum = 0.0f32;
        let mut valid = 0u32;
        for (slot, (&zone, &c)) in grid.iter_mut().zip(self.zones.iter().zip(&self.counts)) {
            if c > 0 {
                let inv = 1.0 / c as f64;
                let lum = (0.2126 * zone[0] + 0.7152 * zone[1] + 0.0722 * zone[2]) * inv;
                let y = (lum as f32).max(0.0);
                *slot = y;
                sum += y;
                valid += 1;
            }
        }
        if valid == 0 {
            return None;
        }
        let inv_mean = 1.0 / (sum / valid as f32).max(1e-4);
        for v in &mut grid {
            *v = (*v * inv_mean).min(4.0);
        }
        Some(grid)
    }
}

/// Center-weighted mean absolute difference between two normalized 16x12 scene
/// signatures: ~0.01-0.03 when still (even at high ISO), > 0.14 when framing
/// or foreground subjects change.
pub fn signature_diff(a: &[f32; ZONES_X * ZONES_Y], b: &[f32; ZONES_X * ZONES_Y]) -> f32 {
    let mut diff_sum = 0.0f32;
    let mut w_sum = 0.0f32;
    for zy in 0..ZONES_Y {
        let inner_y = (ZONES_Y / 4..ZONES_Y - ZONES_Y / 4).contains(&zy);
        for zx in 0..ZONES_X {
            let inner_x = (ZONES_X / 4..ZONES_X - ZONES_X / 4).contains(&zx);
            let w = if inner_x && inner_y { 2.0 } else { 1.0 };
            let i = zy * ZONES_X + zx;
            diff_sum += w * (a[i] - b[i]).abs();
            w_sum += w;
        }
    }
    diff_sum / w_sum.max(1.0)
}

/// An upright preview, BGRA.
pub struct Preview {
    pub width: usize,
    pub height: usize,
    pub bgra: Vec<u8>,
}

/// Scene light to display, by a curve learned from the RedMagic 11 Pro+
/// on a normally exposed scene (a video on a monitor, 2026-10-22): each
/// channel goes through it, as a camera's gamma does, so a saturated
/// colour stays saturated and a bright one turns toward white as its
/// strongest channel tops out. A filmic S: the shadows go deep, the mid
/// tones keep their contrast and the highlights roll off; light past the
/// sensor's clipping (from a photo's short exposures, or a light source)
/// reaches white. Then sRGB encoding.
pub struct Tone {
    /// sRGB code by IEEE-754 float bits above `TONE_BIT_BASE` (128 steps per
    /// octave from 2^-13 to `TONE_RANGE`, 0 below 2^-13).
    lut: Vec<u8>,
}

/// Photographic filmic S-curve through (scene light, display light): maps
/// 18% middle grey near ~0.19 linear (~121/255 sRGB), keeps a gentle natural
/// shadow toe without crushing indoor shadows, and smoothly rolls off HDR
/// highlights up to `TONE_RANGE`. Monotone cubic in log-log between points.
const TONE_POINTS: [(f32, f32); 14] = [
    (0.003, 0.0014),
    (0.01, 0.0055),
    (0.02, 0.013),
    (0.04, 0.030),
    (0.07, 0.060),
    (0.1, 0.095),
    (0.15, 0.155),
    (0.22, 0.235),
    (0.35, 0.37),
    (0.55, 0.54),
    (0.8, 0.70),
    (1.1, 0.82),
    (1.6, 0.91),
    (TONE_RANGE, 1.0),
];
/// Scene light shown as white.
pub const TONE_RANGE: f32 = 4.0;
/// 2^-13 in IEEE-754 f32 bits: below this, `srgb(tone_curve(v)) * 255 < 0.02`.
const TONE_BIT_BASE: u32 = 0x3900_0000;
const TONE_BIT_SHIFT: u32 = 16;
const TONE_LUT_LEN: usize = ((0x4080_0000u32 - TONE_BIT_BASE) >> TONE_BIT_SHIFT) as usize + 1;

impl Default for Tone {
    fn default() -> Self {
        Self::new()
    }
}

impl Tone {
    pub fn new() -> Self {
        let mut lut = Vec::with_capacity(TONE_LUT_LEN);
        lut.push(0);
        for index in 1..TONE_LUT_LEN {
            let bits = TONE_BIT_BASE + ((index as u32) << TONE_BIT_SHIFT);
            let light = f32::from_bits(bits).min(TONE_RANGE);
            lut.push((srgb(tone_curve(light)) * 255.0 + 0.5) as u8);
        }
        Self { lut }
    }

    /// The display colour of scene-linear `rgb`, sRGB encoded.
    #[inline]
    pub fn display(&self, rgb: [f32; 3]) -> [u8; 3] {
        let last = self.lut.len() - 1;
        rgb.map(|value| {
            if value.is_nan() || value <= 0.0 {
                return 0;
            }
            let clamped = value.min(TONE_RANGE);
            let bits = clamped.to_bits();
            let index = (bits.saturating_sub(TONE_BIT_BASE) >> TONE_BIT_SHIFT) as usize;
            self.lut[index.min(last)]
        })
    }

    /// Raw sRGB tone LUT entries for GPU upload.
    pub fn lut(&self) -> &[u8] {
        &self.lut
    }
}

/// `TONE_POINTS` as a monotone cubic (Fritsch-Carlson) in log-log.
fn tone_curve(light: f32) -> f32 {
    let (first_light, first_shown) = TONE_POINTS[0];
    if light <= first_light {
        return light * first_shown / first_light;
    }
    let points = TONE_POINTS.map(|(light, shown)| (light.ln(), shown.ln()));
    let slopes: Vec<f32> = points
        .windows(2)
        .map(|pair| (pair[1].1 - pair[0].1) / (pair[1].0 - pair[0].0))
        .collect();
    let mut tangents = vec![0f32; points.len()];
    tangents[0] = slopes[0];
    tangents[points.len() - 1] = slopes[slopes.len() - 1];
    for index in 1..points.len() - 1 {
        let (before, after) = (slopes[index - 1], slopes[index]);
        tangents[index] = if before * after <= 0.0 {
            0.0
        } else {
            2.0 / (1.0 / before + 1.0 / after)
        };
    }
    let x = light.ln().min(points[points.len() - 1].0);
    let index = points
        .windows(2)
        .position(|pair| x <= pair[1].0)
        .unwrap_or(points.len() - 2);
    let ((x0, y0), (x1, y1)) = (points[index], points[index + 1]);
    let h = x1 - x0;
    let t = (x - x0) / h;
    let (t2, t3) = (t * t, t * t * t);
    let y = (2.0 * t3 - 3.0 * t2 + 1.0) * y0
        + (t3 - 2.0 * t2 + t) * h * tangents[index]
        + (-2.0 * t3 + 3.0 * t2) * y1
        + (t3 - t2) * h * tangents[index + 1];
    y.exp()
}

/// The colour look, learned with the curve: hue turned 4 degrees toward
/// blue about the grey axis, after the sensor's matrix, saturation as it
/// is. Linear, so it folds into the matrix.
const LOOK_SATURATION: f32 = 1.0;
const LOOK_HUE_DEGREES: f32 = -4.0;

pub fn look(ccm: [f32; 9]) -> [f32; 9] {
    let luma = [0.2126f32, 0.7152, 0.0722];
    let (sin, cos) = LOOK_HUE_DEGREES.to_radians().sin_cos();
    let k = 1.0 / 3f32.sqrt();
    // Rodrigues: rotation about (1, 1, 1).
    let rotation = [
        cos + k * k * (1.0 - cos),
        k * k * (1.0 - cos) - k * sin,
        k * k * (1.0 - cos) + k * sin,
        k * k * (1.0 - cos) + k * sin,
        cos + k * k * (1.0 - cos),
        k * k * (1.0 - cos) - k * sin,
        k * k * (1.0 - cos) - k * sin,
        k * k * (1.0 - cos) + k * sin,
        cos + k * k * (1.0 - cos),
    ];
    // look = grey + saturation x rotation x (colour - grey), grey = luma . colour.
    let mut matrix = [0f32; 9];
    for row in 0..3 {
        for column in 0..3 {
            let chroma: f32 = (0..3)
                .map(|inner| {
                    rotation[row * 3 + inner]
                        * (if inner == column { 1.0 } else { 0.0 } - luma[column])
                })
                .sum();
            matrix[row * 3 + column] = luma[column] + LOOK_SATURATION * chroma;
        }
    }
    let mut out = [0f32; 9];
    for row in 0..3 {
        for column in 0..3 {
            out[row * 3 + column] = (0..3)
                .map(|inner| matrix[row * 3 + inner] * ccm[inner * 3 + column])
                .sum();
        }
    }
    out
}

pub fn srgb(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

/// Preview refinement parameters
/// `[chroma_blend, luma_blend, sigma_chroma, shadow_chroma_floor, sharpen_amount]`
/// shared identically between GPU (`preview.wgsl`) and CPU (`isp::preview`).
///
/// Scales smoothly with combined analogue + digital gain: daylight previews get
/// gentle colour-alias cleanup plus subtle overshoot-clamped CAS crispness,
/// while dim high-ISO previews ramp up edge-preserving bilateral chroma/luma
/// denoise and shadow chroma floor attenuation (matching the still-photo ISP).
pub(crate) fn preview_refine_params(
    enhance: bool,
    extra_denoise: bool,
    gain: f32,
    digital: f32,
) -> [f32; 5] {
    if !enhance && !extra_denoise {
        return [0.0; 5];
    }
    let iso = (gain.max(1.0) * digital.max(1.0)).clamp(1.0, 128.0);
    let t = (iso.log2() / 5.5).clamp(0.0, 1.0);
    let boost = if extra_denoise { 1.25 } else { 1.0 };
    let chroma_blend = ((0.28 + 0.58 * t) * boost).clamp(0.0, 0.94);
    let luma_blend = ((0.04 + 0.28 * t) * boost).clamp(0.0, 0.48);
    let sigma_chroma = ((0.055 + 0.11 * t) * boost).clamp(0.04, 0.24);
    let shadow_floor = if iso > 2.0 {
        (0.06 + 0.18 * ((iso - 2.0).sqrt() / 8.0)).clamp(0.0, 0.26)
    } else {
        0.0
    };
    let sharpen_amount = if extra_denoise {
        0.0
    } else {
        (0.18 * (1.0 - t * 1.35)).max(0.0)
    };
    [
        chroma_blend,
        luma_blend,
        sigma_chroma,
        shadow_floor,
        sharpen_amount,
    ]
}

/// Fast 3x3 edge-preserving YCoCg bilateral denoise + shadow chroma floor +
/// low-ISO overshoot-clamped CAS sharpening on a BGRA8 preview buffer, matching
/// the single-pass shared-memory stage in `preview.wgsl`.
fn refine_preview_bgra(bgra: &mut [u8], width: usize, height: usize, params: [f32; 5]) {
    let [
        chroma_blend,
        luma_blend,
        sigma_chroma,
        shadow_floor,
        sharpen_amt,
    ] = params;
    if width < 4
        || height < 4
        || (chroma_blend <= 0.01 && luma_blend <= 0.01 && sharpen_amt <= 0.01)
    {
        return;
    }
    let src = bgra.to_vec();
    let sc = sigma_chroma.max(0.02);
    let sy = sc * 0.48;
    let inv_2sc2 = 0.5 / (sc * sc);
    let inv_2sy2 = 0.5 / (sy * sy);
    let inv_2syg2 = 0.5 / ((sc * 1.1) * (sc * 1.1));
    let w_max = width as isize - 1;
    let h_max = height as isize - 1;
    let workers = std::thread::available_parallelism()
        .map_or(1, |c| c.get())
        .clamp(1, 4)
        .min(height.max(1));
    let rows_per = height.div_ceil(workers);
    let to_ycocg = |buf: &[u8], off: usize| -> (f32, f32, f32) {
        let b = buf[off] as f32 * (1.0 / 255.0);
        let g = buf[off + 1] as f32 * (1.0 / 255.0);
        let r = buf[off + 2] as f32 * (1.0 / 255.0);
        (0.25 * r + 0.5 * g + 0.25 * b, r - b, g - 0.5 * (r + b))
    };
    std::thread::scope(|scope| {
        let mut rest = bgra;
        let src_ref = src.as_slice();
        for w in 0..workers {
            let y0 = w * rows_per;
            if y0 >= height {
                break;
            }
            let y1 = (y0 + rows_per).min(height);
            let (chunk, next) = rest.split_at_mut((y1 - y0) * width * 4);
            rest = next;
            scope.spawn(move || {
                for (ly, y) in (y0..y1).enumerate() {
                    let yi = y as isize;
                    let out_row = ly * width * 4;
                    let src_row = y * width * 4;
                    for x in 0..width {
                        let xi = x as isize;
                        let (cy, cco, ccg) = to_ycocg(src_ref, src_row + x * 4);
                        let (mut sum_y, mut sum_wy) = (0.0f32, 0.0f32);
                        let (mut sum_co, mut sum_cg, mut sum_wc) = (0.0f32, 0.0f32, 0.0f32);
                        let (mut blur_y, mut min_y, mut max_y) = (0.0f32, cy, cy);
                        for ky in -1..=1isize {
                            let ny = (yi + ky).clamp(0, h_max) as usize * width * 4;
                            let wy_s = if ky == 0 { 1.0f32 } else { 0.5 };
                            for kx in -1..=1isize {
                                let nx = (xi + kx).clamp(0, w_max) as usize * 4;
                                let sw = wy_s * if kx == 0 { 1.0f32 } else { 0.5 };
                                let (ny_v, nco, ncg) = to_ycocg(src_ref, ny + nx);
                                blur_y += ny_v * sw;
                                min_y = min_y.min(ny_v);
                                max_y = max_y.max(ny_v);
                                let dy = ny_v - cy;
                                let dco = nco - cco;
                                let dcg = ncg - ccg;
                                let dy2 = dy * dy;
                                let dc2 = dco * dco + dcg * dcg;
                                let wc = sw * (-(dy2 * inv_2syg2 + dc2 * inv_2sc2)).exp();
                                let wy = sw * (-(dy2 * inv_2sy2)).exp();
                                sum_co += nco * wc;
                                sum_cg += ncg * wc;
                                sum_wc += wc;
                                sum_y += ny_v * wy;
                                sum_wy += wy;
                            }
                        }
                        let mut oy = cy + (sum_y / sum_wy.max(1e-6) - cy) * luma_blend;
                        if sharpen_amt > 0.01 {
                            let hp = oy - blur_y * 0.25;
                            let mag = hp.abs();
                            if mag > 0.014 {
                                let cored = hp.signum() * (mag - 0.014);
                                oy = (oy + cored * sharpen_amt)
                                    .clamp((min_y - 0.02).max(0.0), (max_y + 0.02).min(1.0));
                            }
                        }
                        let mut oco = cco + (sum_co / sum_wc.max(1e-6) - cco) * chroma_blend;
                        let mut ocg = ccg + (sum_cg / sum_wc.max(1e-6) - ccg) * chroma_blend;
                        if shadow_floor > 0.001 {
                            let st = (oy / shadow_floor).clamp(0.0, 1.0);
                            let keep = 0.25 + 0.75 * (st * st * (3.0 - 2.0 * st));
                            oco *= keep;
                            ocg *= keep;
                        }
                        let t = oy - 0.5 * ocg;
                        let r = ((t + 0.5 * oco) * 255.0).round().clamp(0.0, 255.0) as u8;
                        let g = ((oy + 0.5 * ocg) * 255.0).round().clamp(0.0, 255.0) as u8;
                        let b = ((t - 0.5 * oco) * 255.0).round().clamp(0.0, 255.0) as u8;
                        let off = out_row + x * 4;
                        chunk[off] = b;
                        chunk[off + 1] = g;
                        chunk[off + 2] = r;
                        chunk[off + 3] = 255;
                    }
                }
            });
        }
    });
}

/// Renders frame `data` (`stride` bytes a row) of `camera` to an
/// upright preview with `rendering`, sensor `gain`, and `digital` gain, and
/// gathers its statistics. `zoom` crops the middle of the frame: the preview
/// and the statistics see only what the photo will.
#[allow(clippy::too_many_arguments)]
pub fn preview(
    data: &[u8],
    stride: usize,
    camera: &Camera,
    rendering: &Rendering,
    gain: f32,
    digital: f32,
    zoom: f32,
    tone: &Tone,
) -> (Preview, Stats) {
    let cells_x = camera.width as usize / 2;
    let cells_y = camera.height as usize / 2;
    let (seen_x, seen_y) = cropped(cells_x, cells_y, zoom);
    let (first_x, first_y) = ((cells_x - seen_x) / 2, (cells_y - seen_y) / 2);
    let step = seen_x.div_ceil(PREVIEW_CELLS).max(1);
    let width = seen_x / step;
    let height = seen_y / step;
    let (out_width, out_height) = turned(width, height, camera.rotation);
    let cell = camera.bayer.cell();
    let black = camera.black;
    let scale = 1.0 / (1023.0 - black);
    let hist_scale = scale * 255.0;
    let clip = camera.clip;
    let knee = clip - CLIP_RAMP;
    let inv_clip_ramp = 1.0 / CLIP_RAMP;
    let [wr, wg, wb] = rendering.wb;
    let m = rendering.ccm;
    let has_shading = !camera.colour.shading.is_empty();
    let is_mtk = matches!(camera.pipeline, Pipeline::MtkSeninf { .. });
    let zone_of_x: Vec<usize> = (0..width).map(|x| x * ZONES_X / width).collect();

    // Precompute AE-space lift LUTs (untuned fast path) and display-space lift
    // LUTs (`display_lift` when `preview_enhance` matches still-photo brightness).
    let enhance = rendering.preview_enhance;
    let ltm_strength = if enhance {
        rendering.preview_ltm_strength
    } else {
        [0.0, 0.0]
    };
    let mut lut_r = [0f32; 1024];
    let mut lut_g = [0f32; 2047];
    let mut lut_b = [0f32; 1024];
    let mut dlut_r = [0f32; 1024];
    let mut dlut_g = [0f32; 2047];
    let mut dlut_b = [0f32; 1024];
    let mut hist_bin = [0u8; 1024];
    for code in 0..1024usize {
        let norm = ((code as f32 - black).max(0.0)) * scale;
        lut_r[code] = lift(norm * wr, digital);
        lut_b[code] = lift(norm * wb, digital);
        dlut_r[code] = if enhance {
            display_lift(norm * wr, digital)
        } else {
            lut_r[code]
        };
        dlut_b[code] = if enhance {
            display_lift(norm * wb, digital)
        } else {
            lut_b[code]
        };
        hist_bin[code] = ((code as f32 - black).max(0.0) * hist_scale).min(255.0) as u8;
    }
    for sum in 0..2047usize {
        let norm = ((sum as f32 * 0.5 - black).max(0.0)) * scale;
        lut_g[sum] = lift(norm * wg, digital);
        dlut_g[sum] = if enhance {
            display_lift(norm * wg, digital)
        } else {
            lut_g[sum]
        };
    }

    // Dynamic work-stealing over output-row strips so big.LITTLE CPUs never
    // stall waiting on a slow core holding a large static slice.
    let workers = std::thread::available_parallelism()
        .map_or(1, |count| count.get())
        .clamp(1, 4)
        .min(out_height.max(1));
    let strip_rows = (out_height / 12).clamp(32, 96);
    let mut bgra = vec![255u8; out_width * out_height * 4];
    let queue = std::sync::Mutex::new(bgra.chunks_mut(strip_rows * out_width * 4).enumerate());
    let black_u16 = black.round().clamp(0.0, 1023.0) as u16;
    let partials: Vec<_> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let queue = &queue;
            let zone_of_x = &zone_of_x;
            let lut_r = &lut_r;
            let lut_g = &lut_g;
            let lut_b = &lut_b;
            let dlut_r = &dlut_r;
            let dlut_g = &dlut_g;
            let dlut_b = &dlut_b;
            let hist_bin = &hist_bin;
            handles.push(scope.spawn(move || {
                const TILE: usize = 8;
                let mut zones = vec![[0f64; 3]; ZONES_X * ZONES_Y];
                let mut counts = vec![0u32; ZONES_X * ZONES_Y];
                let mut histogram = [0u32; 256];
                let mut luminance = 0f64;
                let mut middle = [0u32; 256];
                let mut shader = has_shading.then(|| Shader::new(cells_x));
                let rotated_90_270 = camera.rotation % 180 == 90;
                let mut tile: Vec<[u8; 4]> = Vec::new();
                let clip_u16 = clip as u16;
                let knee_u16 = knee as u16;

                loop {
                    let Some((strip, out_chunk)) = queue.lock().unwrap().next() else {
                        break;
                    };
                    let oy_start = strip * strip_rows;
                    let oy_end = (oy_start + strip_rows).min(out_height);
                    let (x_start, x_end, y_start, y_end) = match camera.rotation {
                        90 => (oy_start, oy_end, 0, height),
                        180 => (0, width, height - oy_end, height - oy_start),
                        270 => (width - oy_end, width - oy_start, 0, height),
                        _ => (0, width, oy_start, oy_end),
                    };
                    let band_w = x_end - x_start;
                    if rotated_90_270 {
                        tile.resize(TILE * band_w, [0; 4]);
                    }
                    let mut y0 = y_start;
                    while y0 < y_end {
                        let y1 = (y0 + TILE).min(y_end);
                        let tile_h = y1 - y0;
                        for y in y0..y1 {
                            let cell_y = first_y + y * step;
                            if let Some(shader) = &mut shader {
                                shader.row(&rendering.shading, cell_y, cells_y);
                            }
                            let zone_row = y * ZONES_Y / height * ZONES_X;
                            let mut row_zones = [[0f32; 3]; ZONES_X];
                            let mut row_zones_u32 = [[0u32; 3]; ZONES_X];
                            let mut row_counts = [0u32; ZONES_X];
                            let tile_row = if rotated_90_270 {
                                &mut tile[(y - y0) * band_w..][..band_w]
                            } else {
                                &mut [][..]
                            };
                            for x in x_start..x_end {
                                let cell_x = first_x + x * step;
                                // Average the step x step block of cells, as the
                                // GPU path does; clipping uses its brightest values.
                                let read = |cx: usize, cy: usize| -> [u16; 4] {
                                    let left = cx * 2;
                                    let top = cy * 2;
                                    let rows = [
                                        &data[top * stride..][..stride],
                                        &data[(top + 1) * stride..][..stride],
                                    ];
                                    let s = |(dx, dy): (usize, usize)| {
                                        let row = rows[dy];
                                        if is_mtk {
                                            let off = (left + dx) * 2;
                                            (u16::from_le_bytes([row[off], row[off + 1]]) >> 4)
                                                .min(1023)
                                        } else {
                                            let px = left + dx;
                                            let group = (px >> 2) * 5;
                                            let sub = px & 3;
                                            let low = (row[group + 4] >> (sub * 2)) & 3;
                                            ((row[group + sub] as u16) << 2) | low as u16
                                        }
                                    };
                                    [s(cell[0]), s(cell[1]), s(cell[2]), s(cell[3])]
                                };
                                let mut sum = [0u32; 4];
                                let mut peak = [0u16; 4];
                                for j in 0..step {
                                    for i in 0..step {
                                        let c = read(cell_x + i, cell_y + j);
                                        for k in 0..4 {
                                            sum[k] += c[k] as u32;
                                            peak[k] = peak[k].max(c[k]);
                                        }
                                    }
                                }
                                let n = (step * step) as u32;
                                let raw = sum.map(|v| ((v + n / 2) / n) as u16);
                                let peakest = peak[0].max(peak[1]).max(peak[2]).max(peak[3]);
                                let brightest = raw[0].max(raw[1]).max(raw[2]).max(raw[3]);
                                let (ae_rgb, mut rgb) = if let Some(shader) = &shader {
                                    let [sr, sg, sb] = shader.at(cell_x);
                                    let r = (raw[0] as f32 - black).max(0.0) * scale * sr;
                                    let g = (((raw[1] + raw[2]) as f32) * 0.5 - black).max(0.0)
                                        * scale
                                        * sg;
                                    let b = (raw[3] as f32 - black).max(0.0) * scale * sb;
                                    if peakest < clip_u16 {
                                        let zone = zone_of_x[x];
                                        row_zones[zone][0] += r;
                                        row_zones[zone][1] += g;
                                        row_zones[zone][2] += b;
                                        row_counts[zone] += 1;
                                    }
                                    let ae = [
                                        lift(r * wr, digital),
                                        lift(g * wg, digital),
                                        lift(b * wb, digital),
                                    ];
                                    let disp = if enhance {
                                        [
                                            display_lift(r * wr, digital),
                                            display_lift(g * wg, digital),
                                            display_lift(b * wb, digital),
                                        ]
                                    } else {
                                        ae
                                    };
                                    (ae, disp)
                                } else {
                                    let g_sum = raw[1] + raw[2];
                                    if peakest < clip_u16 {
                                        let zone = zone_of_x[x];
                                        row_zones_u32[zone][0] +=
                                            raw[0].saturating_sub(black_u16) as u32;
                                        row_zones_u32[zone][1] +=
                                            g_sum.saturating_sub(black_u16 * 2) as u32;
                                        row_zones_u32[zone][2] +=
                                            raw[3].saturating_sub(black_u16) as u32;
                                        row_counts[zone] += 1;
                                    }
                                    (
                                        [
                                            lut_r[raw[0] as usize],
                                            lut_g[g_sum as usize],
                                            lut_b[raw[3] as usize],
                                        ],
                                        [
                                            dlut_r[raw[0] as usize],
                                            dlut_g[g_sum as usize],
                                            dlut_b[raw[3] as usize],
                                        ],
                                    )
                                };
                                let ae_luma =
                                    0.2126 * ae_rgb[0] + 0.7152 * ae_rgb[1] + 0.0722 * ae_rgb[2];
                                luminance += ae_luma as f64;
                                if rendering.processing.centre_meter
                                    && x >= width / 4
                                    && x < width - width / 4
                                    && y >= height / 4
                                    && y < height - height / 4
                                {
                                    middle[(ae_luma.min(1.) * 255. + 0.5) as usize] += 1;
                                }
                                if ltm_strength[0] > 0.01 || ltm_strength[1] > 0.01 {
                                    let disp_luma =
                                        0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
                                    let gain_ltm = preview_ltm_gain(
                                        x,
                                        y,
                                        width,
                                        height,
                                        disp_luma,
                                        &rendering.preview_ltm_base,
                                        ltm_strength,
                                    );
                                    rgb[0] *= gain_ltm;
                                    rgb[1] *= gain_ltm;
                                    rgb[2] *= gain_ltm;
                                }
                                if peakest > knee_u16 {
                                    let clipping =
                                        ((peakest as f32 - knee) * inv_clip_ramp).min(1.0);
                                    let clipped = [
                                        peak[0] >= knee_u16,
                                        peak[1] >= knee_u16 || peak[2] >= knee_u16,
                                        peak[3] >= knee_u16,
                                    ];
                                    rgb = clipped_light(rgb, clipped, clipping);
                                }
                                let [r, g, b] = rgb;
                                histogram[hist_bin[brightest as usize] as usize] += 1;
                                let [red, green, blue] = tone.display([
                                    m[0] * r + m[1] * g + m[2] * b,
                                    m[3] * r + m[4] * g + m[5] * b,
                                    m[6] * r + m[7] * g + m[8] * b,
                                ]);
                                if rotated_90_270 {
                                    tile_row[x - x_start] = [blue, green, red, 255];
                                } else {
                                    let (ox, oy) =
                                        place(x, y, width, height, camera.rotation, camera.mirror);
                                    let at = ((oy - oy_start) * out_width + ox) * 4;
                                    out_chunk[at] = blue;
                                    out_chunk[at + 1] = green;
                                    out_chunk[at + 2] = red;
                                }
                            }
                            if has_shading {
                                for zone in 0..ZONES_X {
                                    for channel in 0..3 {
                                        zones[zone_row + zone][channel] +=
                                            row_zones[zone][channel] as f64;
                                    }
                                    counts[zone_row + zone] += row_counts[zone];
                                }
                            } else {
                                let s = scale as f64;
                                for zone in 0..ZONES_X {
                                    if row_counts[zone] != 0 {
                                        zones[zone_row + zone][0] +=
                                            row_zones_u32[zone][0] as f64 * s;
                                        zones[zone_row + zone][1] +=
                                            row_zones_u32[zone][1] as f64 * (0.5 * s);
                                        zones[zone_row + zone][2] +=
                                            row_zones_u32[zone][2] as f64 * s;
                                        counts[zone_row + zone] += row_counts[zone];
                                    }
                                }
                            }
                        }
                        if rotated_90_270 {
                            let reverse_ox = (camera.rotation == 90) ^ camera.mirror;
                            for lx in 0..band_w {
                                let x = x_start + lx;
                                let oy = if camera.rotation == 90 {
                                    x
                                } else {
                                    width - 1 - x
                                };
                                let row_base = (oy - oy_start) * out_width * 4;
                                if reverse_ox {
                                    let ox_start = height - y1;
                                    let dst_base = row_base + ox_start * 4;
                                    for ty in 0..tile_h {
                                        let px = tile[(tile_h - 1 - ty) * band_w + lx];
                                        out_chunk[dst_base + ty * 4..dst_base + ty * 4 + 4]
                                            .copy_from_slice(&px);
                                    }
                                } else {
                                    let dst_base = row_base + y0 * 4;
                                    for ty in 0..tile_h {
                                        let px = tile[ty * band_w + lx];
                                        out_chunk[dst_base + ty * 4..dst_base + ty * 4 + 4]
                                            .copy_from_slice(&px);
                                    }
                                }
                            }
                        }
                        y0 = y1;
                    }
                }
                (zones, counts, histogram, luminance, middle)
            }));
        }
        handles
            .into_iter()
            .map(|handle| handle.join().expect("preview worker panicked"))
            .collect()
    });

    let mut zones = vec![[0f64; 3]; ZONES_X * ZONES_Y];
    let mut counts = vec![0u32; ZONES_X * ZONES_Y];
    let mut histogram = [0u32; 256];
    let mut luminance = 0f64;
    let mut middle = [0u32; 256];
    for (p_zones, p_counts, p_hist, p_luma, p_middle) in partials {
        for (dst, src) in middle.iter_mut().zip(p_middle) {
            *dst += src;
        }
        for (dst, src) in zones.iter_mut().zip(p_zones) {
            for channel in 0..3 {
                dst[channel] += src[channel];
            }
        }
        for (dst, src) in counts.iter_mut().zip(p_counts) {
            *dst += src;
        }
        for (dst, src) in histogram.iter_mut().zip(p_hist) {
            *dst += src;
        }
        luminance += p_luma;
    }

    let cells = (width * height) as u32;
    let stats = stats_from_raw(&histogram, zones, counts, luminance, cells, &middle);
    if rendering.preview_enhance || rendering.processing.denoise {
        let params = preview_refine_params(
            rendering.preview_enhance,
            rendering.processing.denoise,
            gain,
            digital,
        );
        refine_preview_bgra(&mut bgra, out_width, out_height, params);
    }
    (
        Preview {
            width: out_width,
            height: out_height,
            bgra,
        },
        stats,
    )
}

/// Builds `Stats` from gathered highlight histogram, zone colour sums/counts,
/// and total linear luminance over `cells` sampled Bayer cells.
pub fn stats_from_raw(
    histogram: &[u32; 256],
    zones: Vec<[f64; 3]>,
    counts: Vec<u32>,
    luminance: f64,
    cells: u32,
    middle: &[u32; 256],
) -> Stats {
    let n = middle.iter().sum::<u32>();
    let centre = (n > 0).then(|| {
        // Limit the influence of small reflections, but include clipped cells.
        let sum: u64 = middle
            .iter()
            .enumerate()
            .map(|(i, &v)| i.min(128) as u64 * v as u64)
            .sum();
        (sum as f32 / (255. * n as f32), high_percentile(middle, n))
    });
    Stats {
        mean: (luminance / cells.max(1) as f64) as f32,
        high: percentile(histogram, cells, HIGHLIGHT_SHARE),
        peak_high: percentile(histogram, cells, PEAK_HIGHLIGHT_SHARE),
        centre,
        zones,
        counts,
    }
}

fn high_percentile(histogram: &[u32; 256], cells: u32) -> f32 {
    percentile(histogram, cells, HIGHLIGHT_SHARE)
}

fn percentile(histogram: &[u32; 256], cells: u32, top_share: f32) -> f32 {
    let mut seen = 0;
    let mut high = 1.0;
    for (bin, count) in histogram.iter().enumerate() {
        seen += count;
        if seen as f32 >= cells as f32 * (1.0 - top_share) {
            high = (bin as f32 + 1.0) / 256.0;
            break;
        }
    }
    high
}

/// The most bytes a preview of `camera` takes, at any zoom: it is at most
/// `PREVIEW_CELLS` wide, in the frame's aspect.
pub fn largest_preview(camera: &Camera) -> usize {
    let cells_x = camera.width as usize / 2;
    let cells_y = camera.height as usize / 2;
    let width = cells_x.min(PREVIEW_CELLS);
    let height = width * cells_y / cells_x.max(1) + 2;
    width * height * 4
}

/// The middle `1 / zoom` of `width` x `height`, in whole units.
pub fn cropped(width: usize, height: usize, zoom: f32) -> (usize, usize) {
    let zoom = zoom.max(1.0);
    (
        (width as f32 / zoom) as usize,
        (height as f32 / zoom) as usize,
    )
}

/// A cell some of whose channels (`clipped`) are near clipping, `clipping`
/// of the way: such a channel saw at least as much light as the channels
/// that held, and the light past it is shown. A near grey cell is a light
/// source and goes toward white; a saturated colour keeps its colour.
fn clipped_light(mut rgb: [f32; 3], clipped: [bool; 3], clipping: f32) -> [f32; 3] {
    let held = (0..3)
        .filter(|&channel| !clipped[channel])
        .fold(0f32, |a, channel| a.max(rgb[channel]));
    for channel in 0..3 {
        if clipped[channel] {
            rgb[channel] = rgb[channel].max(held);
        }
    }
    let strongest = rgb[0].max(rgb[1]).max(rgb[2]);
    let weakest = rgb[0].min(rgb[1]).min(rgb[2]);
    let grey = ((weakest / strongest.max(1e-6) - NEUTRAL_FROM) / (NEUTRAL_TO - NEUTRAL_FROM))
        .clamp(0.0, 1.0);
    let white = clipping * grey * grey * (3.0 - 2.0 * grey);
    rgb.map(|value| value + (TONE_RANGE - value) * white)
}

/// One bounded step towards the metered target, or none inside the dead band.
///
/// `ev` moves every target by that many stops (`-3.0..=3.0`). A tapped point,
/// `spot_luma` in linear scene space, takes the place of centre weighting.
fn exposure_step(stats: &Stats, ev: f32, spot_luma: Option<f32>) -> Option<f32> {
    let ev_scale = if ev.is_finite() {
        2f32.powf(ev.clamp(-3.0, 3.0))
    } else {
        1.0
    };
    let target_mean = TARGET_MEAN * ev_scale;
    let target_highlight = HIGHLIGHT * ev_scale;
    let by_mean = target_mean / stats.mean.max(1e-4);
    let by_highlights = target_highlight / stats.high.max(1e-4);
    let spot = spot_luma.filter(|luma| luma.is_finite() && *luma >= 0.0);
    let wanted = if let Some(luma) = spot {
        let weighted = 0.7 * luma + 0.3 * stats.mean;
        (target_mean / weighted.max(1e-4)).min(by_highlights)
    } else if let Some((centre, high)) = stats.centre {
        // Give the subject 70% of the weight, within one stop of whole-frame
        // metering. A bright window can reach clipping while the centre is
        // dark, but keep the centre's own highlights under the usual limit.
        let weighted = 0.7 * centre + 0.3 * stats.mean;
        let subject = (target_mean / weighted.max(1e-4)).clamp(by_mean * 0.5, by_mean * 2.);
        let backlight = ((stats.mean - centre) / target_mean).clamp(0., 1.);
        subject
            .min(by_highlights * (1. + 0.25 * backlight))
            .min(target_highlight / high)
    } else {
        by_mean.min(by_highlights)
    };
    if wanted < AE_DEAD_BAND && wanted > 1.0 / AE_DEAD_BAND {
        return None;
    }
    Some(wanted.sqrt().clamp(1.0 / AE_STEP, AE_STEP))
}

/// How much brighter the metered subject still needs to be to reach the
/// target exposure (`TARGET_MEAN * 2^ev`), ignoring highlight-ceiling clamps.
/// Returns `1.0` when the subject is already at or above target, up to `8.0`
/// in pitch-dark scenes where preview auto-exposure hit its ceiling or was
/// held down by a small bright screen or lamp.
pub fn unmet_demand(
    stats: &Stats,
    wb: [f32; 3],
    digital: f32,
    ev: f32,
    spot_luma: Option<f32>,
) -> f32 {
    let ev_scale = if ev.is_finite() {
        2f32.powf(ev.clamp(-3.0, 3.0))
    } else {
        1.0
    };
    let target_mean = TARGET_MEAN * ev_scale;
    let spot = spot_luma.filter(|luma| luma.is_finite() && *luma >= 0.0);

    let zone_subject = if stats.zones.len() >= ZONES_X * ZONES_Y
        && stats.counts.len() >= ZONES_X * ZONES_Y
        && stats.counts.iter().any(|&c| c > 0)
    {
        let [wr, wg, wb_g] = wb;
        let mut all = [0.0f32; ZONES_X * ZONES_Y];
        let mut centre_sum = 0.0f32;
        let mut centre_n = 0u32;
        let x0 = ZONES_X / 4;
        let x1 = ZONES_X - x0;
        let y0 = ZONES_Y / 4;
        let y1 = ZONES_Y - y0;
        for zy in 0..ZONES_Y {
            for zx in 0..ZONES_X {
                let idx = zy * ZONES_X + zx;
                let count = stats.counts[idx];
                let luma = if count > 0 {
                    let inv = 1.0 / count as f64;
                    let zone = stats.zones[idx];
                    let r = lift((zone[0] * inv) as f32 * wr, digital);
                    let g = lift((zone[1] * inv) as f32 * wg, digital);
                    let b = lift((zone[2] * inv) as f32 * wb_g, digital);
                    (0.2126 * r + 0.7152 * g + 0.0722 * b).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                all[idx] = luma;
                if zx >= x0 && zx < x1 && zy >= y0 && zy < y1 {
                    centre_sum += luma.min(0.50);
                    centre_n += 1;
                }
            }
        }
        all.sort_by(f32::total_cmp);
        let median = all[all.len() / 2];
        let centre = centre_sum / centre_n.max(1) as f32;
        Some(0.70 * centre + 0.30 * median)
    } else {
        None
    };

    let subject_luma = if let Some(luma) = spot {
        let base = zone_subject
            .or_else(|| stats.centre.map(|(c, _)| c))
            .unwrap_or(stats.mean);
        0.75 * luma + 0.25 * base
    } else if let Some(z) = zone_subject {
        z
    } else if let Some((centre, _)) = stats.centre {
        0.75 * centre + 0.25 * stats.mean
    } else {
        stats.mean
    };

    (target_mean / subject_luma.max(2e-3)).clamp(1.0, 8.0)
}

/// The exposure the meter asks for after `stats` were taken at `current`.
pub fn meter(stats: &Stats, current: Exposure, camera: &Camera) -> Option<Exposure> {
    meter_with_ev(stats, current, camera, 0.0, None)
}

/// The exposure the meter asks for with EV compensation (`-3.0..=3.0` stops)
/// and an optional spot luminance reading in linear scene space.
pub fn meter_with_ev(
    stats: &Stats,
    current: Exposure,
    camera: &Camera,
    ev: f32,
    spot_luma: Option<f32>,
) -> Option<Exposure> {
    let factor = exposure_step(stats, ev, spot_luma)?;
    let next = Exposure::of(current.total(camera) * factor, camera);
    let changed = next.lines != current.lines
        || (next.gain - current.gain).abs() > 0.01
        || (next.digital - current.digital).abs() > 0.01;
    changed.then_some(next)
}

/// Computes an exposure applying optional manual shutter time (`exposure_us`)
/// and/or manual gain (`gain`), keeping any `None` axis driven by `auto`
/// (enabling shutter priority, ISO priority, and full manual control).
pub fn manual_exposure(
    exposure_us: Option<u32>,
    gain: Option<f32>,
    auto: Exposure,
    camera: &Camera,
) -> Exposure {
    let snap_lines = |us: f32| -> u32 {
        let step = camera.line_step.max(1);
        let raw = (us / camera.line_us.max(1e-6)).round().max(1.0) as u32;
        let snapped = ((raw + step / 2) / step).max(1) * step;
        snapped.clamp(camera.min_lines, camera.max_lines)
    };
    let apply_gain = |requested: f32| -> (f32, f32) {
        let req = if requested.is_finite() {
            requested.max(1.0)
        } else {
            1.0
        };
        let analogue = camera.applied_gain(req.clamp(1.0, camera.max_gain));
        let digital = (req / analogue.max(1e-6)).clamp(1.0, max_digital(camera));
        (analogue, digital)
    };

    match (exposure_us, gain) {
        (None, None) => auto,
        (Some(us), Some(req_gain)) => {
            let lines = snap_lines(us as f32);
            let (analogue, digital) = apply_gain(req_gain);
            Exposure {
                lines,
                gain: analogue,
                digital,
            }
        }
        (Some(us), None) => {
            let lines = snap_lines(us as f32);
            let total = auto.total(camera);
            let time_us = (lines as f32 * camera.line_us).max(1e-6);
            let (analogue, digital) = apply_gain(total / time_us);
            Exposure {
                lines,
                gain: analogue,
                digital,
            }
        }
        (None, Some(req_gain)) => {
            let (analogue, digital) = apply_gain(req_gain);
            let total = auto.total(camera);
            let wanted_us = total / (analogue * digital).max(1e-6);
            let lines = snap_lines(wanted_us);
            Exposure {
                lines,
                gain: analogue,
                digital,
            }
        }
    }
}

/// Applies manual white balance at `ct` kelvin to `rendering`, updating lens
/// shading for `digital` gain. Uses the calibrated illuminant locus when
/// available, or a smooth Planckian approximation relative to 5500 K on
/// untuned cameras.
pub fn balance_manual(ct: f32, rendering: &mut Rendering, colour: &Colour, digital: f32) {
    let ct = if ct.is_finite() {
        ct.clamp(2000.0, 10_000.0)
    } else {
        SHOWN_CT
    };
    rendering.light = ct;
    rendering.ct = ct;
    rendering.tint = 1.0;
    rendering.shading = shading_at(colour, ct, digital);
    if !colour.locus.is_empty() {
        let (rg, bg) = locus_at(colour, ct);
        rendering.wb = [1.0 / rg.max(1e-4), 1.0, 1.0 / bg.max(1e-4)];
        rendering.ccm = look(ccm_at(colour, ct));
    } else {
        // Planckian mired shift relative to 5500 K around untuned neutral gains
        // [2.0, 1.0, 1.6]. Higher kelvin compensates cooler light (more red,
        // less blue); lower kelvin compensates warmer light (less red, more blue).
        let dm = 1e6 / ct - 1e6 / SHOWN_CT;
        let wr = (2.0 * (-0.00306 * dm).exp()).clamp(0.4, 8.0);
        let wb = (1.6 * (0.00463 * dm).exp()).clamp(0.4, 8.0);
        rendering.wb = [wr, 1.0, wb];
        rendering.ccm = look(ccm_at(colour, ct));
    }
}

/// Inverse sRGB transfer function: display sRGB (0..=1) to display linear (0..=1).
fn srgb_to_linear(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.040_45 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

/// Approximate inverse of `tone_curve`: display linear (0..=1) back to
/// scene-linear light (0..=`TONE_RANGE`).
fn inv_tone_curve(shown: f32) -> f32 {
    if shown <= 0.0 {
        return 0.0;
    }
    let (first_light, first_shown) = TONE_POINTS[0];
    if shown <= first_shown {
        return shown * first_light / first_shown;
    }
    for pair in TONE_POINTS.windows(2) {
        let ((l0, s0), (l1, s1)) = (pair[0], pair[1]);
        if shown <= s1 {
            let t = ((shown - s0) / (s1 - s0).max(1e-6)).clamp(0.0, 1.0);
            return l0 + (l1 - l0) * t;
        }
    }
    TONE_RANGE
}

/// Measures mean scene-linear luminance around (`x`, `y`) in preview 0..1
/// coordinates from a BGRA preview buffer. Works identically for GPU and CPU
/// preview paths.
pub fn spot_luminance(bgra: &[u8], width: usize, height: usize, x: f32, y: f32) -> Option<f32> {
    if width == 0 || height == 0 || bgra.len() < width.checked_mul(height)?.checked_mul(4)? {
        return None;
    }
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    static LUT: std::sync::OnceLock<[f32; 256]> = std::sync::OnceLock::new();
    let lut = LUT.get_or_init(|| {
        std::array::from_fn(|code| inv_tone_curve(srgb_to_linear(code as f32 / 255.0)))
    });

    let half = (width.min(height) / 10).max(1);
    let cx = ((x.clamp(0.0, 1.0) * width as f32) as usize).min(width - 1);
    let cy = ((y.clamp(0.0, 1.0) * height as f32) as usize).min(height - 1);
    let x0 = cx.saturating_sub(half);
    let x1 = (cx + half + 1).min(width);
    let y0 = cy.saturating_sub(half);
    let y1 = (cy + half + 1).min(height);
    let step = if (x1 - x0) * (y1 - y0) > 4096 { 2 } else { 1 };
    let mut sum = 0f64;
    let mut count = 0u64;
    for py in (y0..y1).step_by(step) {
        let row = py * width * 4;
        for px in (x0..x1).step_by(step) {
            let off = row + px * 4;
            let b = lut[bgra[off] as usize];
            let g = lut[bgra[off + 1] as usize];
            let r = lut[bgra[off + 2] as usize];
            sum += (0.2126 * r + 0.7152 * g + 0.0722 * b) as f64;
            count += 1;
        }
    }
    (count > 0).then(|| (sum / count as f64) as f32)
}

/// Moves `rendering` toward the white balance `stats` show.
/// Also sets the lens shading for that light at digital gain `digital`.
///
/// Uses smooth Gaussian locus-proximity weighting and sublinear (`sqrt`) zone
/// luminance normalization so a small bright monitor or lamp cannot overpower
/// neutral surfaces across the rest of the scene.
pub fn balance(stats: &Stats, rendering: &mut Rendering, colour: &Colour, digital: f32) {
    rendering.shading = shading_at(colour, rendering.light, digital);
    let mut sum = [0f64; 3];
    let inv_2sig2 = 0.5 / (LOCUS_SIGMA * LOCUS_SIGMA);
    for (zone, &count) in stats.zones.iter().zip(&stats.counts) {
        if count == 0 {
            continue;
        }
        let g = (zone[1] / count as f64) as f32;
        if g < ZONE_FLOOR {
            continue;
        }
        let (mut rg, mut bg) = ((zone[0] / zone[1]) as f32, (zone[2] / zone[1]) as f32);
        if !rg.is_finite() || !bg.is_finite() {
            continue;
        }
        let w_locus = if colour.locus.is_empty() {
            1.0
        } else {
            let dist = project(colour, &mut rg, &mut bg).1;
            if dist > LOCUS_BAND {
                continue;
            }
            (-(dist * dist) * inv_2sig2).exp()
        };
        // Sublinear brightness weight capped at mid-high luminance prevents a
        // blazing bright screen/lamp in a few zones from dominating the room.
        let w_bright = g.min(0.45).sqrt() as f64;
        let w = w_locus as f64 * w_bright;
        let rg_raw = zone[0] / zone[1];
        let bg_raw = zone[2] / zone[1];
        sum[0] += rg_raw * w;
        sum[1] += w;
        sum[2] += bg_raw * w;
    }
    if sum[1] <= 0.0 {
        // No grey zone: fallback to sublinear grey world over all lit zones.
        for (zone, &count) in stats.zones.iter().zip(&stats.counts) {
            if count == 0 || zone[1] <= 0.0 {
                continue;
            }
            let g = (zone[1] / count as f64) as f32;
            let w = g.min(0.45).sqrt().max(1e-4) as f64;
            sum[0] += (zone[0] / zone[1]) * w;
            sum[1] += w;
            sum[2] += (zone[2] / zone[1]) * w;
        }
        if sum[1] <= 0.0 {
            return;
        }
    }
    let (mut rg, mut bg) = ((sum[0] / sum[1]) as f32, (sum[2] / sum[1]) as f32);
    if !rg.is_finite() || !bg.is_finite() {
        return;
    }
    if colour.locus.is_empty() {
        // No tuning: grey world, shown as measured.
        let target = [1.0 / rg.clamp(0.05, 20.0), 1.0, 1.0 / bg.clamp(0.05, 20.0)];
        for channel in [0, 2] {
            let now = rendering.wb[channel].clamp(0.05, 20.0).ln();
            rendering.wb[channel] = (now + (target[channel].ln() - now) * AWB_SPEED).exp();
        }
        return;
    }
    let (rg_meas, bg_meas) = (rg, bg);
    let light = project(colour, &mut rg, &mut bg).0;
    let mired = 1e6 / rendering.light;
    rendering.light = 1e6 / (mired + (1e6 / light - mired) * AWB_SPEED);
    rendering.ct = shown_ct(rendering.light);

    // Bounded partial compensation for off-locus green/magenta (Duv) illuminant
    // tint (e.g. fluorescent LEDs or tinted indoor ambient light). Moving along
    // the locus pushes rg and bg in opposite directions, whereas perpendicular
    // green/magenta shift pushes both rg and bg in the same direction.
    let tint_log = 0.5 * ((rg_meas / rg.max(1e-4)).ln() + (bg_meas / bg.max(1e-4)).ln());
    let target_tint = (-TINT_STRENGTH * tint_log).exp().clamp(TINT_MIN, TINT_MAX);
    let cur_tint = rendering.tint.clamp(TINT_MIN, TINT_MAX).ln();
    rendering.tint = (cur_tint + (target_tint.ln() - cur_tint) * AWB_SPEED).exp();

    let (rg, bg) = locus_at(colour, rendering.ct);
    rendering.wb = [rendering.tint / rg, 1.0, rendering.tint / bg];
    rendering.ccm = look(ccm_at(colour, rendering.ct));
}

/// The light a scene lit by `light` kelvin is shown as: itself when it is
/// cooler than `SHOWN_CT`, else moved `KEEP_WARM` of the way toward it, in
/// mired.
fn shown_ct(light: f32) -> f32 {
    if light >= SHOWN_CT {
        return light;
    }
    let (from, to) = (1e6 / light, 1e6 / SHOWN_CT);
    1e6 / (from + (to - from) * KEEP_WARM)
}

/// The grey of the locus at `ct` kelvin, interpolated in mired.
fn locus_at(colour: &Colour, ct: f32) -> (f32, f32) {
    let locus = &colour.locus;
    if locus.len() == 1 {
        return (locus[0].rg, locus[0].bg);
    }
    let mired = 1e6 / ct;
    let upper = locus
        .iter()
        .position(|point| point.ct >= ct)
        .unwrap_or(locus.len() - 1)
        .max(1);
    let (a, b) = (&locus[upper - 1], &locus[upper]);
    let t = ((mired - 1e6 / a.ct) / (1e6 / b.ct - 1e6 / a.ct)).clamp(0.0, 1.0);
    (a.rg + (b.rg - a.rg) * t, a.bg + (b.bg - a.bg) * t)
}

/// Moves (`rg`, `bg`) onto the nearest point of the locus; returns that
/// point's colour temperature, interpolated in mired, and how far it moved.
fn project(colour: &Colour, rg: &mut f32, bg: &mut f32) -> (f32, f32) {
    let mut best = (f32::MAX, 0.0, 0.0, 0.0);
    for pair in colour.locus.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        let (dx, dy) = (b.rg - a.rg, b.bg - a.bg);
        let t = (((*rg - a.rg) * dx + (*bg - a.bg) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
        let (px, py) = (a.rg + t * dx, a.bg + t * dy);
        let distance = ((*rg - px).powi(2) + (*bg - py).powi(2)).sqrt();
        if distance < best.0 {
            let mired = 1e6 / a.ct + t * (1e6 / b.ct - 1e6 / a.ct);
            best = (distance, px, py, 1e6 / mired);
        }
    }
    *rg = best.1;
    *bg = best.2;
    (best.3, best.0)
}

/// The colour matrix for a light of `ct` kelvin, interpolated between the
/// tuned ones.
pub fn ccm_at(colour: &Colour, ct: f32) -> [f32; 9] {
    let ccms = &colour.ccms;
    if ccms.is_empty() {
        return [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
    }
    let Some(upper) = ccms.iter().position(|ccm| ccm.ct >= ct) else {
        return ccms[ccms.len() - 1].m;
    };
    if upper == 0 {
        return ccms[0].m;
    }
    let (a, b) = (&ccms[upper - 1], &ccms[upper]);
    let t = (ct - a.ct) / (b.ct - a.ct);
    std::array::from_fn(|index| a.m[index] + (b.m[index] - a.m[index]) * t)
}

/// How sharp `preview` is around (`x`, `y`), 0 to 1 across it.
pub fn sharpness(preview: &Preview, x: f32, y: f32) -> f32 {
    focus_score(&preview.bgra, preview.width, preview.height, x, y, 1.0)
}

/// Contrast-AF sharpness metric at base ISO (delegates to [`focus_score`]).
pub fn sharpness_slice(bgra: &[u8], width: usize, height: usize, x: f32, y: f32) -> f32 {
    focus_score(bgra, width, height, x, y, 1.0)
}

/// Noise-resistant, center-weighted multi-band Tenengrad focus metric around
/// (`x`, `y`) in 0..1 preview coordinates.
///
/// Applies a 3x3 binomial (1-2-1) pre-filter before central-difference
/// gradients so Nyquist single-pixel noise has zero response, adds ISO-scaled
/// noise coring so high-ISO dark grain never creates false peaks, combines
/// fine (stride 1) and medium (stride 2) bands to form a wide smooth funnel
/// even from heavy defocus, and normalizes by local mean luminance so AE steps
/// do not skew the focus curve.
pub fn focus_score(bgra: &[u8], width: usize, height: usize, x: f32, y: f32, iso: f32) -> f32 {
    if width < 8 || height < 8 || bgra.len() < width.saturating_mul(height).saturating_mul(4) {
        return 0.0;
    }
    let half = (width.min(height) / 10).clamp(4, 120);
    let roi_w = (2 * half).min(width);
    let roi_h = (2 * half).min(height);
    if roi_w < 6 || roi_h < 6 {
        return 0.0;
    }
    let xf = if x.is_finite() {
        x.clamp(0.0, 1.0)
    } else {
        0.5
    };
    let yf = if y.is_finite() {
        y.clamp(0.0, 1.0)
    } else {
        0.5
    };
    let cx = (xf * width as f32) as usize;
    let cy = (yf * height as f32) as usize;
    let left = cx.saturating_sub(roi_w / 2).min(width - roi_w);
    let top = cy.saturating_sub(roi_h / 2).min(height - roi_h);

    // Extract luma into a compact L1-resident scratch buffer and apply a
    // separable [1, 2, 1] / 4 binomial filter to kill Nyquist pixel noise.
    let len = roi_w * roi_h;
    let mut tmp = vec![0.0f32; len];
    let mut smooth = vec![0.0f32; len];
    for ry in 0..roi_h {
        let src_row = (top + ry) * width * 4 + left * 4;
        let dst_row = ry * roi_w;
        for rx in 0..roi_w {
            let off = src_row + rx * 4;
            let b = bgra[off] as f32;
            let g = bgra[off + 1] as f32;
            let r = bgra[off + 2] as f32;
            smooth[dst_row + rx] = 0.25 * r + 0.50 * g + 0.25 * b;
        }
    }
    // Horizontal 1-2-1.
    for ry in 0..roi_h {
        let row = ry * roi_w;
        tmp[row] = smooth[row];
        tmp[row + roi_w - 1] = smooth[row + roi_w - 1];
        for rx in 1..roi_w - 1 {
            tmp[row + rx] =
                0.25 * (smooth[row + rx - 1] + 2.0 * smooth[row + rx] + smooth[row + rx + 1]);
        }
    }
    // Vertical 1-2-1.
    for rx in 0..roi_w {
        smooth[rx] = tmp[rx];
        smooth[(roi_h - 1) * roi_w + rx] = tmp[(roi_h - 1) * roi_w + rx];
    }
    for ry in 1..roi_h - 1 {
        let rm = (ry - 1) * roi_w;
        let rc = ry * roi_w;
        let rp = (ry + 1) * roi_w;
        for rx in 0..roi_w {
            smooth[rc + rx] = 0.25 * (tmp[rm + rx] + 2.0 * tmp[rc + rx] + tmp[rp + rx]);
        }
    }

    let iso = if iso.is_finite() {
        iso.clamp(1.0, 128.0)
    } else {
        1.0
    };
    let fine_floor = 1.6 + 1.15 * iso.sqrt();
    let med_floor = 0.70 * fine_floor;
    let mid_x = (roi_w - 1) as f32 * 0.5;
    let mid_y = (roi_h - 1) as f32 * 0.5;
    let inv_hx = 1.0 / mid_x.max(1.0);
    let inv_hy = 1.0 / mid_y.max(1.0);

    let mut energy = 0.0f64;
    let mut luma_sum = 0.0f64;
    let mut w_sum = 0.0f64;
    for ry in 2..roi_h - 2 {
        let wy = 1.0 - 0.65 * ((ry as f32 - mid_y) * inv_hy).abs();
        let rm2 = (ry - 2) * roi_w;
        let rm1 = (ry - 1) * roi_w;
        let rc = ry * roi_w;
        let rp1 = (ry + 1) * roi_w;
        let rp2 = (ry + 2) * roi_w;
        for rx in 2..roi_w - 2 {
            let wx = 1.0 - 0.65 * ((rx as f32 - mid_x) * inv_hx).abs();
            let w = (wx * wy) as f64;
            let fx = smooth[rc + rx + 1] - smooth[rc + rx - 1];
            let fy = smooth[rp1 + rx] - smooth[rm1 + rx];
            let f_mag = (fx * fx + fy * fy).sqrt();
            let f_cored = (f_mag - fine_floor).max(0.0);

            let mx = smooth[rc + rx + 2] - smooth[rc + rx - 2];
            let my = smooth[rp2 + rx] - smooth[rm2 + rx];
            let m_mag = (mx * mx + my * my).sqrt();
            let m_cored = (m_mag - med_floor).max(0.0);

            energy += w * (f_cored * f_cored + 0.35 * m_cored * m_cored) as f64;
            luma_sum += w * smooth[rc + rx] as f64;
            w_sum += w;
        }
    }
    if w_sum <= 0.0 {
        return 0.0;
    }
    let mean = (luma_sum / w_sum) as f32;
    let norm = (mean * mean + 18.0 * 18.0) as f64 * w_sum;
    (energy * 1000.0 / norm) as f32
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use crate::camera::{Bayer, Camera, Ccm, Colour, Facing, LocusPoint, Pipeline};
    use crate::profile::GainModel;

    use super::{
        Exposure, Rendering, Stats, TARGET_MEAN, TONE_POINTS, TONE_RANGE, Tone, balance_manual,
        clipped_light, lift, manual_exposure, meter, meter_with_ev, spot_luminance, tone_curve,
    };

    fn test_camera() -> Camera {
        Camera {
            id: "test".into(),
            model: "test".into(),
            name: "TEST".into(),
            entity: "test".into(),
            media: PathBuf::new(),
            phy: "phy0".into(),
            pipeline: Pipeline::QcomCamss,
            facing: Facing::Back,
            role: None,
            zoom: Some(1.0),
            width: 4000,
            height: 3000,
            bayer: Bayer::Rggb,
            black: 64.0,
            clip: 1000.0,
            line_us: 10.0,
            min_lines: 4,
            max_lines: 5000,
            line_step: 2,
            gain: Some(GainModel {
                m0: 1.0,
                c0: 0.0,
                m1: 0.0,
                c1: 100.0,
            }),
            gain_codes: 100..=1600,
            max_gain: 16.0,
            rotation: 0,
            mirror: false,
            lens: None,
            ois: None,
            colour: Colour::untuned(),
            tuned: false,
            notes: Vec::new(),
        }
    }

    fn test_stats(mean: f32, high: f32) -> Stats {
        Stats {
            mean,
            high,
            peak_high: high,
            centre: None,
            zones: Vec::new(),
            counts: Vec::new(),
        }
    }

    #[test]
    fn curve_goes_through_its_points() {
        for (light, shown) in TONE_POINTS {
            assert!(
                (tone_curve(light) / shown - 1.0).abs() < 1e-3,
                "{light} {}",
                tone_curve(light)
            );
        }
        let mut last = 0.0;
        for step in 1..4000 {
            let value = tone_curve(step as f32 / 1000.0);
            assert!(value >= last);
            last = value;
        }
    }

    #[test]
    fn black_stays_and_light_past_clipping_is_near_white() {
        let tone = Tone::new();
        assert_eq!(tone.display([0.0; 3]), [0; 3]);
        assert_eq!(tone.display([-0.0, f32::NAN, f32::NEG_INFINITY]), [0; 3]);
        assert_eq!(tone.display([f32::INFINITY; 3]), [255; 3]);
        assert!(
            tone.display([TONE_RANGE; 3])
                .iter()
                .all(|&value| value >= 240)
        );
        // The brightest light the sensor holds is not white.
        let [red, ..] = tone.display([0.6; 3]);
        assert!(red < 220, "{red}");
        // A bright saturated blue keeps most of its colour.
        let [red, green, blue] = tone.display([0.2, 0.3, 3.0]);
        assert!(
            blue > 240 && red < 200 && green < 200,
            "{red} {green} {blue}"
        );
    }

    #[test]
    fn clipped_grey_goes_white_and_clipped_colour_stays() {
        // A light source whose green clipped first: no pink, white.
        let light = clipped_light([0.9, 1.0, 0.95], [false, true, false], 1.0);
        assert!(
            light.iter().all(|&value| (value - TONE_RANGE).abs() < 1e-3),
            "{light:?}"
        );
        // A lit blue wall whose blue clipped stays as it was.
        let wall = clipped_light([0.1, 0.4, 1.57], [false, false, true], 1.0);
        assert_eq!(wall, [0.1, 0.4, 1.57]);
    }

    #[test]
    fn digital_gain_lifts_shadows_and_keeps_clipping() {
        assert!((lift(0.01, 6.0) / 0.06 - 1.0).abs() < 0.06);
        assert!((lift(1.0, 6.0) - 1.0).abs() < 1e-6);
        assert_eq!(lift(0.3, 1.0), 0.3);
    }

    #[test]
    fn ev_compensation_scales_exposure_up_and_down() {
        let camera = test_camera();
        let current = Exposure::of(10_000.0, &camera);
        let stats = test_stats(TARGET_MEAN, 0.6);
        // Zero EV on a properly exposed scene is inside the dead band.
        assert!(meter(&stats, current, &camera).is_none());
        // Positive EV raises exposure.
        let brighter = meter_with_ev(&stats, current, &camera, 1.5, None).unwrap();
        assert!(brighter.total(&camera) > current.total(&camera));
        // Negative EV lowers exposure.
        let darker = meter_with_ev(&stats, current, &camera, -1.5, None).unwrap();
        assert!(darker.total(&camera) < current.total(&camera));
        // Extreme EV is clamped to +/-3 stops.
        let clamped_hi = meter_with_ev(&stats, current, &camera, 10.0, None).unwrap();
        let at_max = meter_with_ev(&stats, current, &camera, 3.0, None).unwrap();
        assert_eq!(clamped_hi.lines, at_max.lines);
        assert!((clamped_hi.gain - at_max.gain).abs() < 1e-4);
        // Spot metering overrides toward a dark tapped subject.
        let spot_bright = meter_with_ev(&stats, current, &camera, 0.0, Some(0.04)).unwrap();
        assert!(spot_bright.total(&camera) > current.total(&camera));
    }

    #[test]
    fn manual_exposure_clamps_and_supports_priority_modes() {
        let camera = test_camera();
        let auto = Exposure::of(20_000.0, &camera);
        // Full manual: clamps to min/max lines, snaps to line_step, and spills gain past max_gain to digital.
        let low = manual_exposure(Some(1), Some(0.2), auto, &camera);
        assert_eq!(low.lines, camera.min_lines);
        assert_eq!(low.gain, 1.0);
        assert_eq!(low.digital, 1.0);

        let high = manual_exposure(Some(999_999), Some(32.0), auto, &camera);
        assert_eq!(high.lines, camera.max_lines);
        assert_eq!(high.gain, 16.0);
        assert!((high.digital - 2.0).abs() < 0.05);

        let snapped = manual_exposure(Some(1015), Some(2.0), auto, &camera);
        assert_eq!(snapped.lines % camera.line_step, 0);
        assert!((snapped.gain - 2.0).abs() < 0.02);

        // Shutter priority: fixes lines, adjusts gain to match auto total (20000 us -> 2000 us * 10x).
        let shutter_prio = manual_exposure(Some(2000), None, auto, &camera);
        assert_eq!(shutter_prio.lines, 200);
        assert!((shutter_prio.gain - 10.0).abs() < 0.1);

        // ISO priority: fixes gain (4x), adjusts lines to match auto total (20000 / 4 = 5000 us = 500 lines).
        let iso_prio = manual_exposure(None, Some(4.0), auto, &camera);
        assert!((iso_prio.gain - 4.0).abs() < 0.05);
        assert_eq!(iso_prio.lines, 500);
    }

    #[test]
    fn manual_white_balance_works_tuned_and_untuned() {
        // Untuned camera: higher kelvin raises red gain and lowers blue gain.
        let untuned = Colour::untuned();
        let mut warm = Rendering::neutral(&untuned);
        let mut daylight = Rendering::neutral(&untuned);
        let mut cool = Rendering::neutral(&untuned);
        balance_manual(3000.0, &mut warm, &untuned, 1.0);
        balance_manual(5500.0, &mut daylight, &untuned, 1.0);
        balance_manual(7500.0, &mut cool, &untuned, 1.0);
        assert!((daylight.wb[0] - 2.0).abs() < 1e-3);
        assert!((daylight.wb[2] - 1.6).abs() < 1e-3);
        assert!(warm.wb[0] < daylight.wb[0] && daylight.wb[0] < cool.wb[0]);
        assert!(warm.wb[2] > daylight.wb[2] && daylight.wb[2] > cool.wb[2]);
        assert_eq!(warm.ct, 3000.0);
        assert_eq!(cool.light, 7500.0);

        // Tuned camera: interpolates directly along its locus.
        let tuned = Colour {
            locus: vec![
                LocusPoint {
                    ct: 3000.0,
                    rg: 0.9,
                    bg: 0.35,
                },
                LocusPoint {
                    ct: 6500.0,
                    rg: 0.45,
                    bg: 0.75,
                },
            ],
            ccms: vec![Ccm {
                ct: 5000.0,
                m: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
            }],
            shading: Vec::new(),
        };
        let mut r = Rendering::neutral(&tuned);
        balance_manual(3000.0, &mut r, &tuned, 1.0);
        assert!((r.wb[0] - 1.0 / 0.9).abs() < 1e-3);
        assert!((r.wb[2] - 1.0 / 0.35).abs() < 1e-3);
        balance_manual(6500.0, &mut r, &tuned, 1.0);
        assert!((r.wb[0] - 1.0 / 0.45).abs() < 1e-3);
        assert!((r.wb[2] - 1.0 / 0.75).abs() < 1e-3);
    }

    #[test]
    fn spot_luminance_inverts_preview_tone() {
        let tone = Tone::new();
        let [r, g, b] = tone.display([TARGET_MEAN, TARGET_MEAN, TARGET_MEAN]);
        let mut bgra = Vec::with_capacity(40 * 40 * 4);
        for _ in 0..40 * 40 {
            bgra.extend_from_slice(&[b, g, r, 255]);
        }
        let luma = spot_luminance(&bgra, 40, 40, 0.5, 0.5).unwrap();
        assert!((luma - TARGET_MEAN).abs() < 0.02, "luma={luma}");
        assert!(spot_luminance(&[], 0, 0, 0.5, 0.5).is_none());
    }

    #[test]
    fn focus_score_rejects_high_iso_noise_and_prefers_sharp_center_edges() {
        let (w, h) = (160usize, 120usize);
        // 1. High-frequency 1-pixel checkerboard noise (pure Nyquist noise).
        let mut noisy = vec![255u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let v = if ((x + y) & 1) == 0 { 110u8 } else { 145u8 };
                let off = (y * w + x) * 4;
                noisy[off] = v;
                noisy[off + 1] = v;
                noisy[off + 2] = v;
            }
        }
        let sc_noise = super::focus_score(&noisy, w, h, 0.5, 0.5, 16.0);

        // 2. Real sharp step edge across the center.
        let mut sharp = vec![255u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let v = if x < w / 2 { 60u8 } else { 200u8 };
                let off = (y * w + x) * 4;
                sharp[off] = v;
                sharp[off + 1] = v;
                sharp[off + 2] = v;
            }
        }
        let sc_sharp = super::focus_score(&sharp, w, h, 0.5, 0.5, 16.0);

        // 3. Defocused (blurred) version of the same edge.
        let mut blurry = vec![255u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let t = ((x as f32 - (w as f32 * 0.5 - 6.0)) / 12.0).clamp(0.0, 1.0);
                let v = (60.0 + 140.0 * t).round() as u8;
                let off = (y * w + x) * 4;
                blurry[off] = v;
                blurry[off + 1] = v;
                blurry[off + 2] = v;
            }
        }
        let sc_blurry = super::focus_score(&blurry, w, h, 0.5, 0.5, 16.0);

        assert!(
            sc_noise < 0.01,
            "Nyquist noise should be rejected: {sc_noise}"
        );
        assert!(
            sc_sharp > sc_blurry * 2.0,
            "sharp edge ({sc_sharp}) must beat blurred edge ({sc_blurry})"
        );
    }

    #[test]
    fn awb_resists_small_bright_cool_screen_in_warm_room() {
        let tuned = Colour {
            locus: vec![
                LocusPoint {
                    ct: 2800.0,
                    rg: 0.80,
                    bg: 0.35,
                },
                LocusPoint {
                    ct: 6500.0,
                    rg: 0.40,
                    bg: 0.75,
                },
            ],
            ccms: vec![Ccm {
                ct: 5000.0,
                m: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
            }],
            shading: Vec::new(),
        };
        let n = super::ZONES_X * super::ZONES_Y;
        let mut zones = vec![[0.0f64; 3]; n];
        let mut counts = vec![100u32; n];
        // 180 dim warm neutral room zones (g = 0.04, rg = 0.80, bg = 0.35 -> 2800 K).
        for z in &mut zones {
            let g = 4.0; // sum over 100 cells => mean 0.04
            *z = [g * 0.80, g, g * 0.35];
        }
        // 12 blazing bright cool monitor zones (g = 0.80, 20x brighter -> 6500 K).
        for z in zones.iter_mut().take(12) {
            let g = 80.0;
            *z = [g * 0.40, g, g * 0.75];
        }
        counts.truncate(n);
        let stats = Stats {
            mean: 0.12,
            high: 0.8,
            peak_high: 0.9,
            centre: None,
            zones,
            counts,
        };
        let mut rendering = Rendering::neutral(&tuned);
        for _ in 0..25 {
            super::balance(&stats, &mut rendering, &tuned, 1.0);
        }
        assert!(
            rendering.light < 3800.0,
            "warm room should dominate 12 bright cool monitor zones, got {} K",
            rendering.light
        );
    }
}

#[cfg(test)]
mod metering_tests {
    fn exposure_step(stats: &super::Stats) -> Option<f32> {
        super::exposure_step(stats, 0.0, None)
    }

    fn scene(centre: f32, surround: f32) -> super::Stats {
        let bin = |x: f32| (x * 255.0).round().clamp(0., 255.) as usize;
        let mut middle = [0; 256];
        middle[bin(centre)] = 48;
        let mut histogram = middle;
        histogram[bin(surround)] += 144;
        super::stats_from_raw(
            &histogram,
            vec![],
            vec![],
            (centre + 3. * surround) as f64 * 48.,
            192,
            &middle,
        )
    }

    #[test]
    fn empty_centre_histogram_keeps_whole_frame_metering() {
        let mut histogram = [0; 256];
        histogram[128] = 100;
        let stats = super::stats_from_raw(&histogram, vec![], vec![], 36., 100, &[0; 256]);
        assert_eq!(stats.centre, None);
        assert_eq!(stats.mean, 0.36);
        assert_eq!(stats.high, 129. / 256.);
        let step = exposure_step(&stats).unwrap();
        assert!((step - 0.5_f32.sqrt().max(1. / super::AE_STEP)).abs() < 1e-6);
    }

    #[test]
    fn centre_meter_balances_subject_against_background() {
        let mut backlit = scene(0.045, 0.6);
        let subject = exposure_step(&backlit).unwrap();
        backlit.centre = None;
        let whole = exposure_step(&backlit).unwrap();
        assert!(subject > whole * 1.25 && subject < 1.0);
        assert!(exposure_step(&scene(0.36, 0.02)).unwrap() < 1.0);
        assert!(exposure_step(&scene(0.18, 0.18)).is_none());
        assert!(exposure_step(&scene(1., 0.)).unwrap() < 1.0);
        assert_eq!(exposure_step(&scene(0., 0.)), Some(super::AE_STEP));
    }

    #[test]
    fn centre_meter_settles_from_light_and_dark() {
        for (mid, outer) in [(0.18, 0.18), (0.05, 0.6), (0.32, 0.025), (0.001, 0.001)] {
            for start in [0.01, 100.] {
                let mut gain = start;
                for iteration in 0..40 {
                    let sample = |x: f32| (x * gain).min(1.0);
                    let stats = scene(sample(mid), sample(outer));
                    let Some(step) = exposure_step(&stats) else {
                        if mid == outer {
                            assert!((stats.mean - 0.18).abs() < 0.016);
                        }
                        break;
                    };
                    gain *= step;
                    assert!(iteration < 39, "{mid} {outer} {start} {gain}");
                }
            }
        }
    }

    #[test]
    fn tapped_point_wins_over_the_centre() {
        let stats = scene(0.045, 0.3);
        let mut whole = scene(0.045, 0.3);
        whole.centre = None;
        for luma in [0.03, 0.6] {
            assert_eq!(
                super::exposure_step(&stats, 0.0, Some(luma)),
                super::exposure_step(&whole, 0.0, Some(luma))
            );
        }
        // A reading that is no number leaves the centre in charge.
        assert_eq!(
            super::exposure_step(&stats, 0.0, Some(f32::NAN)),
            exposure_step(&stats)
        );
    }

    #[test]
    fn compensation_moves_centre_metering() {
        let even = scene(0.18, 0.18);
        assert!(exposure_step(&even).is_none());
        assert!(super::exposure_step(&even, 1.0, None).unwrap() > 1.0);
        assert!(super::exposure_step(&even, -1.0, None).unwrap() < 1.0);
    }

    #[test]
    fn unmet_demand_sees_dark_subject_beside_bright_monitor() {
        let n = super::ZONES_X * super::ZONES_Y;
        let mut zones = vec![[0.0; 3]; n];
        let mut counts = vec![100u32; n];
        // Top 3 rows: glowing PC monitor; rest of room + centre subject: pitch dark.
        for zy in 0..super::ZONES_Y {
            for zx in 0..super::ZONES_X {
                let idx = zy * super::ZONES_X + zx;
                if zy < 3 {
                    zones[idx] = [60.0, 80.0, 90.0];
                } else {
                    zones[idx] = [0.20, 0.20, 0.20];
                }
            }
        }
        // One clipped bright zone in the top row.
        counts[4] = 0;
        let dark_with_monitor = super::Stats {
            mean: 0.16,
            high: 0.92,
            peak_high: 0.95,
            centre: None,
            zones,
            counts,
        };
        let demand = super::unmet_demand(&dark_with_monitor, [1.0, 1.0, 1.0], 12.0, 0.0, None);
        assert!(
            demand > 4.0,
            "expected high unmet demand for dark subject beside monitor, got {demand}"
        );

        // Well-lit 18% grey scene has no unmet demand.
        let lit = super::Stats {
            mean: 0.20,
            high: 0.40,
            peak_high: 0.50,
            centre: None,
            zones: vec![[20.0, 20.0, 20.0]; n],
            counts: vec![100u32; n],
        };
        assert_eq!(
            super::unmet_demand(&lit, [1.0, 1.0, 1.0], 1.0, 0.0, None),
            1.0
        );
    }
}
