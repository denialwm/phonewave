//! Computational still-photo ISP for braun.
//!
//! Takes a single frame or a bracketed raw burst and develops it at the
//! sensor's full resolution through a physically grounded pipeline:
//!
//! 1. Lucky reference frame selection (sharpest frame in the reference group)
//!    and coarse-to-fine per-tile motion alignment on log radiance.
//! 2. Noise-model robust temporal merge within each exposure group and across
//!    HDR brackets, rejecting moving subjects while smoothly rolling off
//!    near-clipped highlights.
//! 3. Same-color Bayer bad-pixel correction and bilinear 17x13 lens shading.
//! 4. Edge-directed Hamilton-Adams green reconstruction and color-difference
//!    (R-G, B-G) demosaicing.
//! 5. White balance, digital gain lift, and gain-adaptive variance-stabilized
//!    a-trous bilateral chroma and luma denoising.
//! 6. Halo-free guided-filter local tone mapping (shadow lift and highlight
//!    recovery adapted to the scene's actual dynamic range and ISO).
//! 7. Colour matrix, filmic tone LUT, noise-gated halo-free luminance
//!    sharpening, rotation/mirror/crop, and JPEG + EXIF encoding.
//!
//! When `DevelopOptions::gpu` is supplied, stages 1 through 7 run on Vulkan
//! compute shaders (`crate::photo_gpu`) and fall back transparently to this
//! multi-threaded CPU implementation on error.

use std::fs::File;
use std::io::Write;
use std::sync::Arc;

use crate::camera::{Camera, place, turned};
use crate::gpu::Gpu;
use crate::isp::{self, Rendering, Shader, TONE_RANGE, Tone};

/// Maximum global alignment search radius in 2x2 Bayer cells.
pub(crate) const MAX_SHIFT: i32 = 64;
/// A global shift is accepted only when it clearly lowers unlikeness.
const SHIFT_WORTH: f32 = 0.9;
/// Tile size in 2x2 Bayer cells (16 cells = 32x32 sensor pixels).
pub(crate) const TILE_CELLS: usize = 16;
/// Smooth highlight weight taper width below `camera.clip` (in 10-bit ADU).
pub(crate) const CLIP_TAPER: f32 = 96.0;
/// Clip weight of a warped frame's cell that lies outside the sensor: it holds
/// no data, which is not the same as a clipped cell's 0.
const NO_DATA: f32 = -1.0;
const QUALITY: u8 = 92;

/// Options controlling still JPEG development.
#[derive(Clone)]
pub struct DevelopOptions {
    pub quality: u8,
    pub mirror: bool,
    pub dro: bool,
    /// Stronger halo-free shadow lifting and highlight compression for
    /// brightened low-light captures.
    pub brighten_low_light: bool,
    /// Optional Hexagon NPU neural denoising (`NAFNet-SIDD-width32` via `npud`).
    pub npu_denoise: crate::proto::NpuDenoise,
    pub exif: Option<crate::exif::ExifMetadata>,
    /// Sensor analogue gain at the preview exposure (1.0 = base ISO).
    pub sensor_gain: f32,
    /// Optional shared Vulkan device for GPU compute photo development.
    pub gpu: Option<Arc<Gpu>>,
}

impl std::fmt::Debug for DevelopOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DevelopOptions")
            .field("quality", &self.quality)
            .field("mirror", &self.mirror)
            .field("dro", &self.dro)
            .field("brighten_low_light", &self.brighten_low_light)
            .field("npu_denoise", &self.npu_denoise)
            .field("exif", &self.exif)
            .field("sensor_gain", &self.sensor_gain)
            .field("gpu", &self.gpu.as_ref().map(|g| g.device_name()))
            .finish()
    }
}

impl Default for DevelopOptions {
    fn default() -> Self {
        Self {
            quality: QUALITY,
            mirror: false,
            dro: false,
            brighten_low_light: false,
            npu_denoise: crate::proto::NpuDenoise::Off,
            exif: None,
            sensor_gain: 1.0,
            gpu: None,
        }
    }
}

/// Physical noise and post-processing tuning derived from gain, burst depth,
/// and per-camera `.isp` settings. Shared identically by CPU and Vulkan paths.
#[derive(Clone, Copy, Debug)]
pub(crate) struct NoiseProfile {
    /// Effective post-merge ISO multiplier: `(gain * digital) / sqrt(frames)`.
    pub eff_iso: f32,
    /// Variance-stabilized chroma bilateral range sigma (in sqrt-linear units).
    pub sigma_chroma: f32,
    /// Variance-stabilized luma guide sigma for chroma denoising.
    pub sigma_luma_guide: f32,
    /// Variance-stabilized luma bilateral range sigma.
    pub sigma_luma: f32,
    /// Blend weight for pass-1 spatial luma denoise (`0.0..=0.70`).
    pub luma_blend: f32,
    /// Blend weight for pass-2 (stride 2) medium-scale luma denoise in dark
    /// high-ISO scenes (`0.0` below `eff_iso == 5.0`, up to `0.42`).
    pub luma_blend_pass2: f32,
    /// Blend weight for pass-3 (stride 4) coarse luma denoise in extreme
    /// high-ISO dark scenes (`0.0` below `eff_iso == 12.0`, up to `0.26`).
    pub luma_blend_pass3: f32,
    /// Blend weight for spatial chroma denoise (`0.0..=1.0`).
    pub chroma_blend: f32,
    /// Shadow luminance floor (in sqrt-linear Y) below which residual chroma
    /// noise is gently attenuated to prevent high-ISO magenta dark floors.
    pub shadow_chroma_floor: f32,
    /// Minimum chroma retention below `shadow_chroma_floor` (`0.20` normal,
    /// stepping down to `0.06` at extreme ISO so dark floors stay neutral).
    pub shadow_chroma_min_keep: f32,
    /// Whether to run two extra wide a-trous chroma passes (strides 4 and 8,
    /// 31x31 px effective window) to eliminate large high-ISO chroma blotches.
    pub coarse_chroma_passes: bool,
    /// Unsharp mask strength (in sRGB luminance units).
    pub sharpen_amount: f32,
    /// Unsharp mask noise coring threshold (in sRGB luminance units).
    pub sharpen_coring: f32,
}

impl NoiseProfile {
    pub(crate) fn compute(
        sensor_gain: f32,
        digital: f32,
        effective_frames: f32,
        extra_denoise: bool,
        brighten: bool,
    ) -> Self {
        let base_iso = (sensor_gain.max(1.0) * digital.max(1.0)) / effective_frames.max(1.0).sqrt();
        let eff_iso = if extra_denoise {
            base_iso * 1.35
        } else {
            base_iso
        };
        let sqrt_iso = eff_iso.sqrt();
        // Chroma noise is perceptually much more offensive than luma grain;
        // scale smoothly from gentle cleanup at base ISO to strong blotch
        // suppression in dark high-ISO scenes.
        let sigma_chroma = (0.045 + 0.042 * sqrt_iso).clamp(0.04, 0.34);
        let sigma_luma_guide = (0.065 + 0.032 * sqrt_iso).clamp(0.06, 0.28);
        let sigma_luma = (0.025 + 0.028 * sqrt_iso).clamp(0.02, 0.22);
        let chroma_blend = ((eff_iso - 0.15) / (eff_iso + 0.85)).clamp(0.0, 0.96);
        let luma_blend = ((eff_iso - 0.80) / (eff_iso + 4.5)).clamp(0.0, 0.68);
        let luma_blend_pass2 = if eff_iso > 5.0 {
            ((eff_iso - 5.0) / (eff_iso + 14.0)).clamp(0.0, 0.42)
        } else {
            0.0
        };
        let luma_blend_pass3 = if eff_iso > 12.0 {
            (luma_blend_pass2 * 0.55).clamp(0.0, 0.26)
        } else {
            0.0
        };
        let shadow_chroma_floor = if eff_iso > 1.5 {
            (0.03 + 0.042 * (eff_iso - 1.5).sqrt()).clamp(0.0, 0.28)
        } else {
            0.0
        };
        let shadow_chroma_min_keep = if eff_iso > 5.0 {
            (0.20 - 0.14 * ((eff_iso - 5.0) / 15.0).clamp(0.0, 1.0)).clamp(0.06, 0.20)
        } else {
            0.20
        };
        let coarse_chroma_passes = eff_iso > 4.0;
        let (sharpen_amount, sharpen_coring) = if brighten && effective_frames >= 4.0 {
            // Multi-frame denoise leaves flat shadows clean while coring
            // keeps residual noise untouched, so real edges can stay crisp.
            (
                (0.42 / (1.0 + 0.16 * eff_iso)).clamp(0.16, 0.42),
                (0.014 + 0.005 * sqrt_iso).clamp(0.014, 0.045),
            )
        } else {
            (
                (0.42 / (1.0 + 0.42 * eff_iso)).clamp(0.06, 0.42),
                (0.012 + 0.005 * sqrt_iso).clamp(0.012, 0.045),
            )
        };
        Self {
            eff_iso,
            sigma_chroma,
            sigma_luma_guide,
            sigma_luma,
            luma_blend,
            luma_blend_pass2,
            luma_blend_pass3,
            chroma_blend,
            shadow_chroma_floor,
            shadow_chroma_min_keep,
            coarse_chroma_passes,
            sharpen_amount,
            sharpen_coring,
        }
    }

    /// Strips classical spatial luma smoothing and pre-NPU sharpening when the
    /// neural NPU denoiser will run on the developed sRGB image, keeping linear
    /// chroma-blotch, purple-fringe, and shadow-floor cleanup intact while
    /// preserving full luminance sharpness for the network.
    pub(crate) fn for_npu_prepass(mut self) -> Self {
        self.luma_blend = 0.0;
        self.luma_blend_pass2 = 0.0;
        self.luma_blend_pass3 = 0.0;
        self.sharpen_amount = 0.0;
        self
    }

    /// Gentle post-NPU luminance unsharp mask tuned for noise-free neural output.
    pub(crate) fn for_npu_post_sharpen(self) -> Self {
        Self {
            sharpen_amount: 0.28,
            sharpen_coring: 0.008,
            ..self
        }
    }
}

/// Raw ADU noise standard deviation for a 10-bit sensor sample `val` above black
/// captured at approximate analogue gain `gain`.
#[inline]
pub(crate) fn raw_sigma(val: f32, gain: f32) -> f32 {
    let g = gain.max(1.0);
    let read = 0.6 + 0.25 * g;
    let shot = 0.12 * g * val.max(0.0);
    (read * read + shot).sqrt()
}

/// Hue-preserving scalar gain for still-photo digital lift: linear `digital`
/// in shadows and midtones, rolling off smoothly based on the pixel's peak
/// channel so HDR-recovered screens, LEDs, and lamps keep vivid colour ratios
/// instead of washing out toward white.
#[inline]
pub(crate) fn photo_lift_gain(peak: f32, digital: f32) -> f32 {
    if digital <= 1.0 {
        return digital;
    }
    let p = peak.max(0.0);
    let cap = 2.40f32;
    let k = (digital / cap - 1.0).max(0.0);
    digital / (1.0 + k * p)
}

/// Estimates a bracket group's analogue gain relative to the preview exposure.
#[inline]
pub(crate) fn estimate_group_gain(group_exp: f32, base_exp: f32, base_gain: f32) -> f32 {
    let ratio = (group_exp / base_exp.max(1.0)).clamp(0.05, 4.0);
    if ratio < 1.0 {
        (base_gain.max(1.0) * ratio).max(1.0)
    } else {
        base_gain.max(1.0)
    }
}

/// Picks the reference exposure group for burst alignment and inter-group
/// ghost checking: the non-empty group closest to `base` in log-exposure space.
pub(crate) fn pick_ref_group(groups: &[Group], base: f32) -> usize {
    let target = base.max(1e-6);
    groups
        .iter()
        .enumerate()
        .filter(|(_, g)| !g.frames.is_empty())
        .min_by(|(_, a), (_, b)| {
            let da = (a.exposure.max(1e-6) / target).ln().abs();
            let db = (b.exposure.max(1e-6) / target).ln().abs();
            da.total_cmp(&db)
        })
        .map_or(0, |(idx, _)| idx)
}

/// Scene-adaptive parameters for halo-free guided-filter local tone mapping.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LtmParams {
    /// Maximum shadow lift in stops applied to deep base-layer shadows.
    pub shadow_lift_stops: f32,
    /// Highlight compression factor applied to bright base-layer regions.
    pub highlight_pull: f32,
    /// Subtle edge-preserving local micro-contrast ("clarity") boost on small
    /// detail amplitudes, automatically fading to 0 at high ISO.
    pub clarity: f32,
    /// Base log2 luminance knee below which shadow lifting starts.
    pub shadow_knee: f32,
    /// Base log2 luminance knee above which highlight compression starts.
    pub hi_knee: f32,
    /// Smooth roll-in width for highlight compression.
    pub hi_softness: f32,
    /// Deep-black noise floor anchor in log2 luminance (`-100.0` disables the
    /// toe taper for normal shots; `-7.6` in brightened low-light keeps true
    /// black backgrounds clean and dark while lifting dark subjects).
    pub black_anchor: f32,
    /// Whether local tone mapping is active for this frame.
    pub enabled: bool,
}

impl LtmParams {
    /// Computes natural, scene-adaptive LTM parameters from a 256-bin log2
    /// luminance histogram covering `[LTM_HIST_MIN, LTM_HIST_MAX]` stops.
    pub(crate) fn from_histogram(
        hist: &[u32; 256],
        dro: bool,
        brighten: bool,
        eff_iso: f32,
        multi_exposure: bool,
    ) -> Self {
        let total: u64 = hist.iter().map(|&c| c as u64).sum();
        if total == 0 {
            return Self {
                shadow_lift_stops: 0.0,
                highlight_pull: 0.0,
                clarity: 0.0,
                shadow_knee: -1.5,
                hi_knee: -0.4,
                hi_softness: 1.2,
                black_anchor: -100.0,
                enabled: false,
            };
        }
        let percentile = |p: f64| -> f32 {
            let target = (total as f64 * p) as u64;
            let mut acc = 0u64;
            for (idx, &count) in hist.iter().enumerate() {
                acc += count as u64;
                if acc >= target {
                    let frac = (idx as f32 + 0.5) / 256.0;
                    return LTM_HIST_MIN + frac * (LTM_HIST_MAX - LTM_HIST_MIN);
                }
            }
            LTM_HIST_MAX
        };
        let l05 = percentile(0.05);
        let l50 = percentile(0.50);
        let l99 = percentile(0.99);
        let span = (l99 - l05).max(0.0);

        if brighten {
            // Optional low-light brightening: anchor the deepest noise floor so
            // black walls/desks stay richly dark, lift dark subjects strongly,
            // and pull bright HDR screens/lamps down into vivid readable tones.
            let iso_atten = 1.0 / (1.0 + 0.03 * eff_iso.max(0.0).sqrt());
            // 18% grey sits at log2(0.18) = -2.47 stops; only treat midtones
            // as dark when l50 sits clearly below that.
            let shadow_gap = (-3.0 - l05).max(0.0)
                + (-2.6 - l50).max(0.0) * 0.9
                + (l50 - l05 - 2.4).max(0.0) * 0.45;
            let mut shadow_need = (shadow_gap / 3.0).clamp(0.0, 1.0);
            if multi_exposure && span > 4.5 {
                shadow_need = shadow_need.max(((span - 4.5) / 3.5).clamp(0.0, 0.85));
            }
            if dro {
                shadow_need = shadow_need.max(0.85);
            }
            let mut hi_need = ((l99 - (-0.6)) / 1.6).clamp(0.0, 1.0);
            if multi_exposure && l99 > -0.4 {
                hi_need = hi_need.max(0.78);
            }
            if dro {
                hi_need = hi_need.max(0.65);
            }
            let max_shadow = 1.85;
            let max_hi = if multi_exposure { 0.84 } else { 0.58 };
            let shadow_lift_stops = max_shadow * shadow_need * iso_atten;
            let highlight_pull = max_hi * hi_need;
            let clarity = (0.16 / (1.0 + 0.12 * eff_iso.max(0.0))).clamp(0.0, 0.16);
            let enabled = shadow_lift_stops > 0.02 || highlight_pull > 0.02 || clarity > 0.02;
            return Self {
                shadow_lift_stops,
                highlight_pull,
                clarity,
                shadow_knee: -0.80,
                hi_knee: if multi_exposure { -1.10 } else { -0.80 },
                hi_softness: if multi_exposure { 0.45 } else { 0.65 },
                black_anchor: -7.6,
                enabled,
            };
        }

        // Only engage shadow lift when shadows are truly deep relative to
        // midtones/highlights, gently moderating at extreme ISO so dark skies stay clean.
        let iso_atten = 1.0 / (1.0 + 0.06 * eff_iso.max(0.0).sqrt());
        let shadow_gap = (-3.2 - l05).max(0.0) + (l50 - l05 - 2.6).max(0.0) * 0.5;
        let mut shadow_need = (shadow_gap / 3.0).clamp(0.0, 1.0);
        let mut hi_need = ((l99 - (-0.1)) / 2.0).clamp(0.0, 1.0);

        if multi_exposure && span > 5.0 {
            shadow_need = shadow_need.max(((span - 5.0) / 4.0).clamp(0.0, 0.7));
        }
        if dro {
            shadow_need = shadow_need.max(0.78);
            hi_need = hi_need.max(0.65);
        }

        let max_shadow = if dro { 1.10 } else { 0.65 };
        let max_hi = if dro { 0.42 } else { 0.34 };
        let shadow_lift_stops = max_shadow * shadow_need * iso_atten;
        let highlight_pull = max_hi * hi_need;
        let clarity = (0.14 / (1.0 + 0.45 * eff_iso.max(0.0))).clamp(0.0, 0.14);
        let enabled = shadow_lift_stops > 0.02 || highlight_pull > 0.02 || clarity > 0.02;
        Self {
            shadow_lift_stops,
            highlight_pull,
            clarity,
            shadow_knee: -1.5,
            hi_knee: -0.4,
            hi_softness: 1.2,
            black_anchor: -100.0,
            enabled,
        }
    }

    /// Maps base-layer log2 luminance `b` smoothly: lifts shadows below
    /// `shadow_knee` (anchored above `black_anchor` so deep sensor dark floors
    /// stay crisp black), pulls bright highlights above `hi_knee`, and keeps
    /// normal midtones monotonic and natural.
    #[inline]
    pub(crate) fn map_base(&self, b: f32) -> f32 {
        let s = (self.shadow_knee - b).max(0.0);
        let t_toe = ((b - self.black_anchor) / 2.6).clamp(0.0, 1.0);
        let toe = t_toe * t_toe * (3.0 - 2.0 * t_toe);
        let lift = self.shadow_lift_stops * toe * (1.0 - (-s / 2.2).exp()) * (s / (s + 0.8));
        let h = (b - self.hi_knee).max(0.0);
        let pull = self.highlight_pull * h * (h / (h + self.hi_softness));
        b + lift - pull
    }
}

pub(crate) const LTM_HIST_MIN: f32 = -10.0;
pub(crate) const LTM_HIST_MAX: f32 = 4.0;
pub(crate) const GUIDED_EPS: f32 = 0.22;

/// Dynamic range optimization gain on scene-linear luminance: gently lifts
/// shadows while softly rolling off highlights (kept for small frames and tests).
fn dro_scale(lum: f32) -> f32 {
    let l = lum.max(0.0);
    let shadow_lift = 1.0 + 0.75 / (1.0 + (l / 0.08).powf(1.3));
    let highlight_roll = 1.0 / (1.0 + (l - 0.55).max(0.0) * 0.35);
    shadow_lift * highlight_roll
}

/// Frames taken at one exposure.
pub struct Group {
    /// Microseconds x gain.
    pub exposure: f32,
    pub frames: Vec<Vec<u8>>,
}

/// One channel of an image.
#[derive(Clone)]
struct Plane {
    width: usize,
    height: usize,
    data: Vec<f32>,
}

impl Plane {
    fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            data: vec![0.0; width * height],
        }
    }

    #[inline]
    fn at(&self, x: usize, y: usize) -> f32 {
        self.data[y * self.width + x]
    }
}

type Rgb = [Plane; 3];

/// Worker thread count for parallel CPU stages.
fn worker_count(height: usize) -> usize {
    if height < 64 {
        return 1;
    }
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 8)
}

/// Smooth C1 cubic highlight validity weight: 1.0 well below `clip`,
/// rolling off smoothly over `CLIP_TAPER` ADU to 0.0 at `clip`.
#[inline]
fn clip_weight(peak: f32, clip: f32) -> f32 {
    let t = ((clip - peak) / CLIP_TAPER).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// A frame's green per 2x2 cell over black (for alignment) and its peak
/// sample per cell (for smooth per-frame clip weighting).
fn green_and_peak(data: &[u8], stride: usize, camera: &Camera) -> (Plane, Plane) {
    let (width, height) = (camera.width as usize / 2, camera.height as usize / 2);
    let mut plane = Plane::new(width, height);
    let mut peak = Plane::new(width, height);
    let cell = camera.bayer.cell();
    let workers = worker_count(height);
    let rows_per = height.div_ceil(workers);
    std::thread::scope(|scope| {
        let mut g_rest = plane.data.as_mut_slice();
        let mut p_rest = peak.data.as_mut_slice();
        for w in 0..workers {
            let y0 = w * rows_per;
            if y0 >= height {
                break;
            }
            let y1 = (y0 + rows_per).min(height);
            let len = (y1 - y0) * width;
            let (g_chunk, g_next) = g_rest.split_at_mut(len);
            let (p_chunk, p_next) = p_rest.split_at_mut(len);
            g_rest = g_next;
            p_rest = p_next;
            scope.spawn(move || {
                for (ly, y) in (y0..y1).enumerate() {
                    let rows = [
                        &data[2 * y * stride..][..stride],
                        &data[(2 * y + 1) * stride..][..stride],
                    ];
                    let base = ly * width;
                    for x in 0..width {
                        let raw = cell.map(|(dx, dy)| camera.sample(rows[dy], 2 * x + dx));
                        p_chunk[base + x] = raw[0].max(raw[1]).max(raw[2]).max(raw[3]);
                        g_chunk[base + x] = (raw[1] + raw[2]) * 0.5 - camera.black;
                    }
                }
            });
        }
    });
    (plane, peak)
}

/// Sharpness score of a green plane for lucky reference frame selection:
/// mean absolute gradient on the inner 60% of the frame (higher = sharper).
fn frame_sharpness(plane: &Plane) -> f32 {
    if plane.width < 8 || plane.height < 8 {
        return 0.0;
    }
    let x0 = plane.width / 5;
    let x1 = plane.width - x0 - 1;
    let y0 = plane.height / 5;
    let y1 = plane.height - y0 - 1;
    let step = (plane.width / 256).max(1);
    let mut sum = 0.0f64;
    let mut count = 0u64;
    for y in (y0..y1).step_by(step) {
        let row = y * plane.width;
        let next = (y + 1) * plane.width;
        for x in (x0..x1).step_by(step) {
            let c = plane.data[row + x];
            let dx = (plane.data[row + x + 1] - c).abs();
            let dy = (plane.data[next + x] - c).abs();
            sum += (dx + dy) as f64;
            count += 1;
        }
    }
    if count == 0 {
        0.0
    } else {
        (sum / count as f64) as f32
    }
}

/// Picks the sharpest frame index in a group ("lucky imaging").
fn sharpest_index(guides: &[Plane]) -> usize {
    guides
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| frame_sharpness(a).total_cmp(&frame_sharpness(b)))
        .map_or(0, |(idx, _)| idx)
}

/// Orders frames sharpest-first and drops motion-blurred outliers whose
/// sharpness falls below 80% of the sharpest frame (keeping at least half the
/// group so burst denoising stays strong).
pub(crate) fn select_sharp_frame_order(scores: &[f32]) -> Vec<usize> {
    if scores.len() <= 2 {
        let mut idx: Vec<usize> = (0..scores.len()).collect();
        idx.sort_by(|&a, &b| scores[b].total_cmp(&scores[a]));
        return idx;
    }
    let mut ranked: Vec<usize> = (0..scores.len()).collect();
    ranked.sort_by(|&a, &b| scores[b].total_cmp(&scores[a]));
    let best = scores[ranked[0]];
    if best <= 1e-5 {
        return ranked;
    }
    let min_keep = scores.len().div_ceil(2).max(2);
    let cutoff = best * 0.80;
    let mut out = Vec::with_capacity(scores.len());
    for (pos, idx) in ranked.into_iter().enumerate() {
        if pos < min_keep || scores[idx] >= cutoff {
            out.push(idx);
        }
    }
    out
}

/// Log radiance of the green channel (exposure-normalized).
fn guide(green: &Plane, exposure: f32) -> Plane {
    let mut plane = Plane::new(green.width, green.height);
    let inv = 1e4 / exposure.max(1e-6);
    for (out, &value) in plane.data.iter_mut().zip(&green.data) {
        *out = (1.0 + value.max(0.0) * inv).ln();
    }
    plane
}

fn halve(plane: &Plane) -> Plane {
    let out_w = (plane.width / 2).max(1);
    let out_h = (plane.height / 2).max(1);
    let mut out = Plane::new(out_w, out_h);
    for y in 0..out_h {
        let y0 = (2 * y).min(plane.height - 1);
        let y1 = (2 * y + 1).min(plane.height - 1);
        for x in 0..out_w {
            let x0 = (2 * x).min(plane.width - 1);
            let x1 = (2 * x + 1).min(plane.width - 1);
            out.data[y * out_w + x] =
                0.25 * (plane.at(x0, y0) + plane.at(x1, y0) + plane.at(x0, y1) + plane.at(x1, y1));
        }
    }
    out
}

fn pyramid(plane: Plane, levels: usize) -> Vec<Plane> {
    let mut out = vec![plane];
    for _ in 1..levels {
        let last = out.last().unwrap();
        if last.width < 4 || last.height < 4 {
            break;
        }
        out.push(halve(last));
    }
    out
}

/// How unlike `a` and `b` shifted by (`dx`, `dy`) are over the middle of
/// the image: one minus their correlation, 0 for the same picture.
fn unlikeness(a: &Plane, b: &Plane, dx: i32, dy: i32, margin: usize) -> f32 {
    let step = (a.width / 256).max(1);
    let (mut sa, mut sb, mut saa, mut sbb, mut sab, mut n) = (0f64, 0f64, 0f64, 0f64, 0f64, 0f64);
    for y in (margin..a.height - margin).step_by(step) {
        let by = (y as i32 + dy) as usize;
        for x in (margin..a.width - margin).step_by(step) {
            let bx = (x as i32 + dx) as usize;
            let (va, vb) = (a.at(x, y) as f64, b.at(bx, by) as f64);
            sa += va;
            sb += vb;
            saa += va * va;
            sbb += vb * vb;
            sab += va * vb;
            n += 1.0;
        }
    }
    let covariance = sab - sa * sb / n;
    let spread = ((saa - sa * sa / n) * (sbb - sb * sb / n)).sqrt();
    if spread <= 0.0 {
        return 1.0;
    }
    (1.0 - covariance / spread) as f32
}

/// Global shift in 2x2 cells plus post-alignment unlikeness (`0` = identical,
/// `> 0.42` = severe unalignable motion/rotation).
fn align_with_score(reference: &[Plane], frame: &[Plane]) -> ((i32, i32), f32) {
    let found = search(reference, frame);
    let margin = MAX_SHIFT as usize + 2;
    let (a, b) = (&reference[0], &frame[0]);
    if a.width <= 2 * margin || a.height <= 2 * margin {
        return ((0, 0), 0.0);
    }
    let still = unlikeness(a, b, 0, 0, margin);
    if found == (0, 0) {
        return ((0, 0), still);
    }
    let shifted = unlikeness(a, b, found.0, found.1, margin);
    if shifted < still * SHIFT_WORTH {
        (found, shifted)
    } else {
        ((0, 0), still)
    }
}

/// Global shift in 2x2 cells that lays `frame` on `reference`, coarse to fine.
fn align(reference: &[Plane], frame: &[Plane]) -> (i32, i32) {
    align_with_score(reference, frame).0
}

fn search(reference: &[Plane], frame: &[Plane]) -> (i32, i32) {
    let levels = reference.len().min(frame.len());
    let (mut dx, mut dy) = (0, 0);
    for level in (0..levels).rev() {
        dx *= 2;
        dy *= 2;
        let search = if level == levels - 1 {
            MAX_SHIFT >> level
        } else {
            1
        };
        let margin = (MAX_SHIFT >> level) as usize + 2;
        let (a, b) = (&reference[level], &frame[level]);
        if a.width <= 2 * margin || a.height <= 2 * margin {
            continue;
        }
        let mut best = (f32::MAX, dx, dy);
        for oy in -search..=search {
            for ox in -search..=search {
                let (cx, cy) = (dx + ox, dy + oy);
                if cx.unsigned_abs() as usize >= margin || cy.unsigned_abs() as usize >= margin {
                    continue;
                }
                let score = unlikeness(a, b, cx, cy, margin);
                if score < best.0 {
                    best = (score, cx, cy);
                }
            }
        }
        (dx, dy) = (best.1, best.2);
    }
    (dx, dy)
}

/// Per-tile sub-cell floating-point motion field (`TILE_CELLS x TILE_CELLS` tiles).
pub(crate) struct TileField {
    pub tiles_x: usize,
    pub tiles_y: usize,
    /// `(dx, dy)` in 2x2 Bayer cells for each tile (with sub-cell parabolic precision).
    pub shifts: Vec<(f32, f32)>,
}

impl TileField {
    pub(crate) fn uniform(cells_x: usize, cells_y: usize, shift: (i32, i32)) -> Self {
        let tiles_x = cells_x.div_ceil(TILE_CELLS).max(1);
        let tiles_y = cells_y.div_ceil(TILE_CELLS).max(1);
        Self {
            tiles_x,
            tiles_y,
            shifts: vec![(shift.0 as f32, shift.1 as f32); tiles_x * tiles_y],
        }
    }

    #[inline]
    pub(crate) fn at_cell(&self, cx: usize, cy: usize) -> (f32, f32) {
        let u = ((cx as f32 + 0.5) / TILE_CELLS as f32 - 0.5).clamp(0.0, (self.tiles_x - 1) as f32);
        let v = ((cy as f32 + 0.5) / TILE_CELLS as f32 - 0.5).clamp(0.0, (self.tiles_y - 1) as f32);
        let x0 = (u as usize).min(self.tiles_x - 1);
        let x1 = (x0 + 1).min(self.tiles_x - 1);
        let y0 = (v as usize).min(self.tiles_y - 1);
        let y1 = (y0 + 1).min(self.tiles_y - 1);
        let fx = u - x0 as f32;
        let fy = v - y0 as f32;
        let s00 = self.shifts[y0 * self.tiles_x + x0];
        let s10 = self.shifts[y0 * self.tiles_x + x1];
        let s01 = self.shifts[y1 * self.tiles_x + x0];
        let s11 = self.shifts[y1 * self.tiles_x + x1];
        let tx0 = s00.0 + (s10.0 - s00.0) * fx;
        let tx1 = s01.0 + (s11.0 - s01.0) * fx;
        let ty0 = s00.1 + (s10.1 - s00.1) * fx;
        let ty1 = s01.1 + (s11.1 - s01.1) * fx;
        (tx0 + (tx1 - tx0) * fy, ty0 + (ty1 - ty0) * fy)
    }
}

/// Zero-mean L1 patch distance over `[x0..x1) x [y0..y1)` shifted by `(dx, dy)`
/// in `b`. Mean subtraction keeps matching invariant to bracket exposure offset.
#[allow(clippy::too_many_arguments)]
fn tile_zm_l1(
    a: &Plane,
    b: &Plane,
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
    dx: i32,
    dy: i32,
) -> f32 {
    let bw = b.width as i32;
    let bh = b.height as i32;
    let mut sum_a = 0.0f32;
    let mut sum_b = 0.0f32;
    let mut count = 0u32;
    for y in y0..y1 {
        let by = (y as i32 + dy).clamp(0, bh - 1) as usize;
        let a_row = y * a.width;
        let b_row = by * b.width;
        for x in x0..x1 {
            let bx = (x as i32 + dx).clamp(0, bw - 1) as usize;
            sum_a += a.data[a_row + x];
            sum_b += b.data[b_row + bx];
            count += 1;
        }
    }
    if count == 0 {
        return f32::MAX;
    }
    let delta_mean = (sum_a - sum_b) / count as f32;
    let mut sad = 0.0f32;
    for y in y0..y1 {
        let by = (y as i32 + dy).clamp(0, bh - 1) as usize;
        let a_row = y * a.width;
        let b_row = by * b.width;
        for x in x0..x1 {
            let bx = (x as i32 + dx).clamp(0, bw - 1) as usize;
            sad += (a.data[a_row + x] - b.data[b_row + bx] - delta_mean).abs();
        }
    }
    sad / count as f32
}

/// Computes coarse-to-fine per-tile motion vectors seeded by the global shift.
/// Handles local camera roll, parallax, and OIS drift while locking flat or
/// clipped reference tiles to the global shift and median-filtering outliers.
fn align_tiles(
    reference: &[Plane],
    frame: &[Plane],
    global: (i32, i32),
    ref_clip_guide: f32,
) -> TileField {
    let (a0, b0) = (&reference[0], &frame[0]);
    let tiles_x = a0.width.div_ceil(TILE_CELLS).max(1);
    let tiles_y = a0.height.div_ceil(TILE_CELLS).max(1);
    if a0.width < TILE_CELLS * 2 || a0.height < TILE_CELLS * 2 || reference.len() < 2 {
        return TileField::uniform(a0.width, a0.height, global);
    }
    let (a1, b1) = (&reference[1], &frame[1]);
    let global_f = (global.0 as f32, global.1 as f32);
    let mut shifts = vec![global_f; tiles_x * tiles_y];
    let workers = worker_count(tiles_y);
    let rows_per = tiles_y.div_ceil(workers);
    std::thread::scope(|scope| {
        let mut rest = shifts.as_mut_slice();
        for w in 0..workers {
            let ty0 = w * rows_per;
            if ty0 >= tiles_y {
                break;
            }
            let ty1 = (ty0 + rows_per).min(tiles_y);
            let (chunk, next) = rest.split_at_mut((ty1 - ty0) * tiles_x);
            rest = next;
            scope.spawn(move || {
                for (lty, ty) in (ty0..ty1).enumerate() {
                    let y0 = ty * TILE_CELLS;
                    let y1 = (y0 + TILE_CELLS).min(a0.height);
                    let hy0 = (y0 / 2).min(a1.height.saturating_sub(1));
                    let hy1 = (y1.div_ceil(2)).min(a1.height).max(hy0 + 1);
                    for tx in 0..tiles_x {
                        let x0 = tx * TILE_CELLS;
                        let x1 = (x0 + TILE_CELLS).min(a0.width);
                        // Lock flat or clipped reference tiles to the global shift so
                        // short HDR brackets never match texture against saturated white.
                        let mut min_a = f32::MAX;
                        let mut max_a = f32::MIN;
                        let mut clipped = 0u32;
                        let mut total = 0u32;
                        for y in y0..y1 {
                            let row = y * a0.width;
                            for x in x0..x1 {
                                let v = a0.data[row + x];
                                min_a = min_a.min(v);
                                max_a = max_a.max(v);
                                if v >= ref_clip_guide {
                                    clipped += 1;
                                }
                                total += 1;
                            }
                        }
                        if max_a - min_a < 0.04 || clipped * 4 >= total {
                            chunk[lty * tiles_x + tx] = global_f;
                            continue;
                        }

                        let hx0 = (x0 / 2).min(a1.width.saturating_sub(1));
                        let hx1 = (x1.div_ceil(2)).min(a1.width).max(hx0 + 1);

                        // Level-1 coarse local search: +-2 half-res cells (= +-4 cells).
                        let g1x = global.0 / 2;
                        let g1y = global.1 / 2;
                        let mut best1 = (f32::MAX, g1x, g1y);
                        for oy in -2..=2 {
                            for ox in -2..=2 {
                                let cx = g1x + ox;
                                let cy = g1y + oy;
                                let d2 = (ox * ox + oy * oy) as f32;
                                let cost = tile_zm_l1(a1, b1, hx0, hy0, hx1, hy1, cx, cy)
                                    * (1.0 + 0.005 * d2)
                                    + 1e-4 * d2;
                                if cost < best1.0 {
                                    best1 = (cost, cx, cy);
                                }
                            }
                        }

                        // Level-0 fine search around level-1 winner: +-2 cells.
                        let base_x = best1.1 * 2;
                        let base_y = best1.2 * 2;
                        let global_sad = tile_zm_l1(a0, b0, x0, y0, x1, y1, global.0, global.1);
                        let mut best0 = (global_sad, global.0, global.1);
                        let mut grid = [1e30f32; 25];
                        for oy in -2..=2 {
                            for ox in -2..=2 {
                                let cx = base_x + ox;
                                let cy = base_y + oy;
                                let ddx = cx - global.0;
                                let ddy = cy - global.1;
                                if ddx.abs() > 8 || ddy.abs() > 8 {
                                    continue;
                                }
                                let d2 = (ddx * ddx + ddy * ddy) as f32;
                                let cost = tile_zm_l1(a0, b0, x0, y0, x1, y1, cx, cy)
                                    * (1.0 + 0.0015 * d2)
                                    + 2e-5 * d2;
                                grid[((oy + 2) * 5 + (ox + 2)) as usize] = cost;
                                if cost < best0.0 {
                                    best0 = (cost, cx, cy);
                                }
                            }
                        }
                        // Accept integer local shift when it improves on global by >= 8%,
                        // and apply 1D quadratic parabolic sub-cell refinement on the
                        // 5x5 SAD neighborhood for sub-pixel burst alignment (~0.15 px).
                        let (win_x, win_y) = if best0.0 < global_sad * 0.92 {
                            (best0.1, best0.2)
                        } else {
                            global
                        };
                        let mut sub_x = 0.0f32;
                        let mut sub_y = 0.0f32;
                        let ox = win_x - base_x;
                        let oy = win_y - base_y;
                        if (-1..=1).contains(&ox) && (-1..=1).contains(&oy) {
                            let idx = ((oy + 2) * 5 + (ox + 2)) as usize;
                            let c0 = grid[idx];
                            let cl = grid[idx - 1];
                            let cr = grid[idx + 1];
                            let cu = grid[idx - 5];
                            let cd = grid[idx + 5];
                            if c0 < 1e20 && cl < 1e20 && cr < 1e20 {
                                let denom = cl + cr - 2.0 * c0;
                                if denom > 1e-6 {
                                    sub_x = (0.5 * (cl - cr) / denom).clamp(-0.48, 0.48);
                                }
                            }
                            if c0 < 1e20 && cu < 1e20 && cd < 1e20 {
                                let denom = cu + cd - 2.0 * c0;
                                if denom > 1e-6 {
                                    sub_y = (0.5 * (cu - cd) / denom).clamp(-0.48, 0.48);
                                }
                            }
                        }
                        chunk[lty * tiles_x + tx] = (win_x as f32 + sub_x, win_y as f32 + sub_y);
                    }
                }
            });
        }
    });
    let mut field = TileField {
        tiles_x,
        tiles_y,
        shifts,
    };
    smooth_tile_shifts(&mut field);
    field
}

/// 3x3 component-wise median filter over the tile motion field to eliminate
/// isolated outlier tiles near clipped or low-texture boundaries.
fn smooth_tile_shifts(field: &mut TileField) {
    if field.tiles_x < 3 || field.tiles_y < 3 {
        return;
    }
    let src = field.shifts.clone();
    let (w, h) = (field.tiles_x, field.tiles_y);
    for ty in 0..h {
        for tx in 0..w {
            let mut xs = [0.0f32; 9];
            let mut ys = [0.0f32; 9];
            let mut k = 0;
            for dy in -1isize..=1 {
                let ny = (ty as isize + dy).clamp(0, h as isize - 1) as usize;
                for dx in -1isize..=1 {
                    let nx = (tx as isize + dx).clamp(0, w as isize - 1) as usize;
                    let s = src[ny * w + nx];
                    xs[k] = s.0;
                    ys[k] = s.1;
                    k += 1;
                }
            }
            xs.sort_by(f32::total_cmp);
            ys.sort_by(f32::total_cmp);
            field.shifts[ty * w + tx] = (xs[4], ys[4]);
        }
    }
}

/// `index` folded back into `0..length` by whole 2x2 cells, preserving Bayer phase.
#[inline]
fn fold(index: isize, length: usize) -> usize {
    let length = length as isize;
    let folded = if index < 0 {
        index + 2 * ((1 - index) / 2)
    } else if index >= length {
        index - 2 * ((index - length) / 2 + 1)
    } else {
        index
    };
    folded.clamp(0, length - 1) as usize
}

/// Catmull-Rom cubic interpolation weights for fractional coordinate `t` in `0..1`.
#[inline]
fn catmull_rom_weights(t: f32) -> [f32; 4] {
    let t2 = t * t;
    let t3 = t2 * t;
    [
        -0.5 * t + t2 - 0.5 * t3,
        1.0 - 2.5 * t2 + 1.5 * t3,
        0.5 * t + 2.0 * t2 - 1.5 * t3,
        -0.5 * t2 + 0.5 * t3,
    ]
}

/// Unpacks one raw frame aligned by `tiles` into a full-resolution linear Bayer
/// plane (codes above black) and a cell-level clip weight plane, `NO_DATA`
/// where the frame does not reach. Uses fast direct copy for near-integer cell
/// shifts and edge-clamped Catmull-Rom same-color Bayer interpolation for
/// fractional sub-cell shifts.
fn unpack_aligned(
    frame: &[u8],
    stride: usize,
    camera: &Camera,
    tiles: &TileField,
) -> (Plane, Plane) {
    let (width, height) = (camera.width as usize, camera.height as usize);
    let (cells_x, cells_y) = (width / 2, height / 2);
    let mut bayer = Plane::new(width, height);
    let mut clip_w = Plane::new(cells_x, cells_y);
    let has_subpixel = tiles
        .shifts
        .iter()
        .any(|&(sx, sy)| (sx - sx.round()).abs() >= 0.02 || (sy - sy.round()).abs() >= 0.02);

    // Pre-unpack once into linear floats when sub-cell Catmull-Rom resampling is
    // active so 4x4 taps never decode packed MIPI RAW10 bits redundantly.
    let src_planes = has_subpixel.then(|| {
        let mut raw_b = Plane::new(width, height);
        let mut raw_p = Plane::new(cells_x, cells_y);
        let workers = worker_count(cells_y);
        let rows_per = cells_y.div_ceil(workers);
        std::thread::scope(|scope| {
            let mut b_rest = raw_b.data.as_mut_slice();
            let mut p_rest = raw_p.data.as_mut_slice();
            for w in 0..workers {
                let cy0 = w * rows_per;
                if cy0 >= cells_y {
                    break;
                }
                let cy1 = (cy0 + rows_per).min(cells_y);
                let (bc, bn) = b_rest.split_at_mut((cy1 - cy0) * 2 * width);
                let (pc, pn) = p_rest.split_at_mut((cy1 - cy0) * cells_x);
                b_rest = bn;
                p_rest = pn;
                scope.spawn(move || {
                    for (lcy, cy) in (cy0..cy1).enumerate() {
                        let r0 = &frame[(2 * cy) * stride..][..stride];
                        let r1 = &frame[(2 * cy + 1) * stride..][..stride];
                        let d0 = 2 * lcy * width;
                        let d1 = (2 * lcy + 1) * width;
                        let pb = lcy * cells_x;
                        for cx in 0..cells_x {
                            let s00 = camera.sample(r0, 2 * cx);
                            let s10 = camera.sample(r0, 2 * cx + 1);
                            let s01 = camera.sample(r1, 2 * cx);
                            let s11 = camera.sample(r1, 2 * cx + 1);
                            pc[pb + cx] = s00.max(s10).max(s01).max(s11);
                            bc[d0 + 2 * cx] = s00 - camera.black;
                            bc[d0 + 2 * cx + 1] = s10 - camera.black;
                            bc[d1 + 2 * cx] = s01 - camera.black;
                            bc[d1 + 2 * cx + 1] = s11 - camera.black;
                        }
                    }
                });
            }
        });
        (raw_b, raw_p)
    });

    let workers = worker_count(cells_y);
    let rows_per = cells_y.div_ceil(workers);
    std::thread::scope(|scope| {
        let mut b_rest = bayer.data.as_mut_slice();
        let mut c_rest = clip_w.data.as_mut_slice();
        let src_ref = src_planes.as_ref();
        for w in 0..workers {
            let cy0 = w * rows_per;
            if cy0 >= cells_y {
                break;
            }
            let cy1 = (cy0 + rows_per).min(cells_y);
            let (b_chunk, b_next) = b_rest.split_at_mut((cy1 - cy0) * 2 * width);
            let (c_chunk, c_next) = c_rest.split_at_mut((cy1 - cy0) * cells_x);
            b_rest = b_next;
            c_rest = c_next;
            scope.spawn(move || {
                let cx_max = cells_x as isize - 1;
                let cy_max = cells_y as isize - 1;
                for (lcy, cy) in (cy0..cy1).enumerate() {
                    let dst0 = 2 * lcy * width;
                    let dst1 = (2 * lcy + 1) * width;
                    let c_base = lcy * cells_x;
                    for cx in 0..cells_x {
                        let (sx_f, sy_f) = tiles.at_cell(cx, cy);
                        let rx = sx_f.round();
                        let ry = sy_f.round();
                        if (sx_f - rx).abs() < 0.02 && (sy_f - ry).abs() < 0.02 {
                            let dx = rx as i32;
                            let dy = ry as i32;
                            let scx = cx as isize + dx as isize;
                            let scy = cy as isize + dy as isize;
                            let in_bounds = scx >= 0 && scx <= cx_max && scy >= 0 && scy <= cy_max;
                            let sy0 = fold(2 * scy, height);
                            let sy1 = fold(sy0 as isize + 1, height);
                            let sx0 = fold(2 * scx, width);
                            let sx1 = fold(sx0 as isize + 1, width);
                            if let Some((raw_b, raw_p)) = src_ref {
                                let sr0 = sy0 * width;
                                let sr1 = sy1 * width;
                                b_chunk[dst0 + 2 * cx] = raw_b.data[sr0 + sx0];
                                b_chunk[dst0 + 2 * cx + 1] = raw_b.data[sr0 + sx1];
                                b_chunk[dst1 + 2 * cx] = raw_b.data[sr1 + sx0];
                                b_chunk[dst1 + 2 * cx + 1] = raw_b.data[sr1 + sx1];
                                let peak = raw_p.data[(sy0 / 2) * cells_x + (sx0 / 2)];
                                c_chunk[c_base + cx] = if in_bounds {
                                    clip_weight(peak, camera.clip)
                                } else {
                                    NO_DATA
                                };
                            } else {
                                let r0 = &frame[sy0 * stride..][..stride];
                                let r1 = &frame[sy1 * stride..][..stride];
                                let s00 = camera.sample(r0, sx0);
                                let s10 = camera.sample(r0, sx1);
                                let s01 = camera.sample(r1, sx0);
                                let s11 = camera.sample(r1, sx1);
                                let peak = s00.max(s10).max(s01).max(s11);
                                c_chunk[c_base + cx] = if in_bounds {
                                    clip_weight(peak, camera.clip)
                                } else {
                                    NO_DATA
                                };
                                b_chunk[dst0 + 2 * cx] = s00 - camera.black;
                                b_chunk[dst0 + 2 * cx + 1] = s10 - camera.black;
                                b_chunk[dst1 + 2 * cx] = s01 - camera.black;
                                b_chunk[dst1 + 2 * cx + 1] = s11 - camera.black;
                            }
                            continue;
                        }
                        let (raw_b, raw_p) = src_ref.unwrap();
                        let bx = sx_f.floor() as isize;
                        let by = sy_f.floor() as isize;
                        let fx = sx_f - bx as f32;
                        let fy = sy_f - by as f32;
                        let wx = catmull_rom_weights(fx);
                        let wy = catmull_rom_weights(fy);
                        let base_cx = cx as isize + bx;
                        let base_cy = cy as isize + by;
                        let in_bounds = base_cx >= 0
                            && (base_cx + 1) <= cx_max
                            && base_cy >= 0
                            && (base_cy + 1) <= cy_max;

                        // Conservative peak across the 2x2 bilinear cell corners so
                        // clipped pixels never bleed into unclipped neighbors.
                        let pcx0 = base_cx.clamp(0, cx_max) as usize;
                        let pcx1 = (base_cx + 1).clamp(0, cx_max) as usize;
                        let pcy0 = base_cy.clamp(0, cy_max) as usize;
                        let pcy1 = (base_cy + 1).clamp(0, cy_max) as usize;
                        let peak = raw_p.data[pcy0 * cells_x + pcx0]
                            .max(raw_p.data[pcy0 * cells_x + pcx1])
                            .max(raw_p.data[pcy1 * cells_x + pcx0])
                            .max(raw_p.data[pcy1 * cells_x + pcx1]);
                        c_chunk[c_base + cx] = if in_bounds {
                            clip_weight(peak, camera.clip)
                        } else {
                            NO_DATA
                        };

                        let xs: [usize; 4] = [
                            (base_cx - 1).clamp(0, cx_max) as usize * 2,
                            pcx0 * 2,
                            pcx1 * 2,
                            (base_cx + 2).clamp(0, cx_max) as usize * 2,
                        ];
                        let ys: [usize; 4] = [
                            (base_cy - 1).clamp(0, cy_max) as usize * 2,
                            pcy0 * 2,
                            pcy1 * 2,
                            (base_cy + 2).clamp(0, cy_max) as usize * 2,
                        ];

                        let mut vals = [0.0f32; 4];
                        for (ch, (sub_x, sub_y)) in [(0usize, 0usize), (1, 0), (0, 1), (1, 1)]
                            .into_iter()
                            .enumerate()
                        {
                            let mut acc = 0.0f32;
                            let mut lo = f32::MAX;
                            let mut hi = f32::MIN;
                            for (j, &ry_base) in ys.iter().enumerate() {
                                let row = (ry_base + sub_y) * width;
                                let mut row_acc = 0.0f32;
                                for (i, &rx_base) in xs.iter().enumerate() {
                                    let v = raw_b.data[row + rx_base + sub_x];
                                    if (j == 1 || j == 2) && (i == 1 || i == 2) {
                                        lo = lo.min(v);
                                        hi = hi.max(v);
                                    }
                                    row_acc += v * wx[i];
                                }
                                acc += row_acc * wy[j];
                            }
                            vals[ch] = acc.clamp(lo, hi);
                        }
                        b_chunk[dst0 + 2 * cx] = vals[0];
                        b_chunk[dst0 + 2 * cx + 1] = vals[1];
                        b_chunk[dst1 + 2 * cx] = vals[2];
                        b_chunk[dst1 + 2 * cx + 1] = vals[3];
                    }
                }
            });
        }
    });
    (bayer, clip_w)
}

/// Robustly merges all frames within a single exposure group against the group's
/// sharpest anchor frame (already aligned to the global reference). Returns
/// `(mean_bayer_adu, sum_weights_per_cell, mean_clip_weight_per_cell)`, the last
/// over the frames that have data in the cell, and 1 where none has.
#[allow(clippy::too_many_arguments)]
fn merge_group(
    group: &Group,
    stride: usize,
    camera: &Camera,
    ref_pyramid: &[Plane],
    ref_clip_guide: f32,
    group_gain: f32,
    is_ref_group: bool,
    ref_sharp_idx: usize,
) -> (Plane, Plane, Plane) {
    let (width, height) = (camera.width as usize, camera.height as usize);
    let (cells_x, cells_y) = (width / 2, height / 2);
    let levels = 5;

    // Build guides & pyramids for every frame in the group.
    let mut frame_guides = Vec::with_capacity(group.frames.len());
    for frame in &group.frames {
        let (g, _) = green_and_peak(frame, stride, camera);
        frame_guides.push(guide(&g, group.exposure));
    }
    let scores: Vec<f32> = frame_guides.iter().map(frame_sharpness).collect();
    let frame_order = select_sharp_frame_order(&scores);
    let anchor_idx = if is_ref_group {
        ref_sharp_idx
    } else {
        frame_order[0]
    };
    let rest_order: Vec<usize> = frame_order
        .into_iter()
        .filter(|&i| i != anchor_idx)
        .collect();

    // Align and unpack the group anchor first.
    let anchor_tiles = if is_ref_group {
        TileField::uniform(cells_x, cells_y, (0, 0))
    } else {
        let pyr = pyramid(frame_guides[anchor_idx].clone(), levels);
        let gshift = align(ref_pyramid, &pyr);
        align_tiles(ref_pyramid, &pyr, gshift, ref_clip_guide)
    };
    let (anchor_bayer, anchor_cw) =
        unpack_aligned(&group.frames[anchor_idx], stride, camera, &anchor_tiles);

    if rest_order.is_empty() {
        let (mut weight, mut clip) = (anchor_cw.clone(), anchor_cw);
        for (w, c) in weight.data.iter_mut().zip(&mut clip.data) {
            if *w < 0.0 {
                (*w, *c) = (0.0, 1.0);
            }
        }
        return (anchor_bayer, weight, clip);
    }

    let mut accum = Plane::new(width, height);
    let mut weight = Plane::new(cells_x, cells_y);
    let mut clip_sum = Plane::new(cells_x, cells_y);
    // Frames without data per cell.
    let mut missed = Plane::new(cells_x, cells_y);

    // Seed with anchor frame (weight = anchor_cw).
    for cy in 0..cells_y {
        let c_row = cy * cells_x;
        let r0 = 2 * cy * width;
        let r1 = (2 * cy + 1) * width;
        for cx in 0..cells_x {
            let cw = anchor_cw.data[c_row + cx];
            if cw < 0.0 {
                missed.data[c_row + cx] = 1.0;
                continue;
            }
            weight.data[c_row + cx] = cw;
            clip_sum.data[c_row + cx] = cw;
            if cw > 0.0 {
                accum.data[r0 + 2 * cx] = anchor_bayer.data[r0 + 2 * cx] * cw;
                accum.data[r0 + 2 * cx + 1] = anchor_bayer.data[r0 + 2 * cx + 1] * cw;
                accum.data[r1 + 2 * cx] = anchor_bayer.data[r1 + 2 * cx] * cw;
                accum.data[r1 + 2 * cx + 1] = anchor_bayer.data[r1 + 2 * cx + 1] * cw;
            }
        }
    }

    // Align and noise-model-merge each remaining sharp frame into the group,
    // dropping frames that shook past global alignment range.
    let mut merged_frames = 1usize;
    for idx in rest_order {
        let frame = &group.frames[idx];
        let pyr = pyramid(frame_guides[idx].clone(), levels);
        let (gshift, score) = align_with_score(ref_pyramid, &pyr);
        if score > 0.42 {
            continue;
        }
        merged_frames += 1;
        let tiles = align_tiles(ref_pyramid, &pyr, gshift, ref_clip_guide);
        let (cur_bayer, cur_cw) = unpack_aligned(frame, stride, camera, &tiles);

        let workers = worker_count(cells_y);
        let rows_per = cells_y.div_ceil(workers);
        std::thread::scope(|scope| {
            let mut a_rest = accum.data.as_mut_slice();
            let mut w_rest = weight.data.as_mut_slice();
            let mut cs_rest = clip_sum.data.as_mut_slice();
            let mut m_rest = missed.data.as_mut_slice();
            for w in 0..workers {
                let cy0 = w * rows_per;
                if cy0 >= cells_y {
                    break;
                }
                let cy1 = (cy0 + rows_per).min(cells_y);
                let (a_chunk, a_next) = a_rest.split_at_mut((cy1 - cy0) * 2 * width);
                let (w_chunk, w_next) = w_rest.split_at_mut((cy1 - cy0) * cells_x);
                let (cs_chunk, cs_next) = cs_rest.split_at_mut((cy1 - cy0) * cells_x);
                let (m_chunk, m_next) = m_rest.split_at_mut((cy1 - cy0) * cells_x);
                a_rest = a_next;
                w_rest = w_next;
                cs_rest = cs_next;
                m_rest = m_next;
                let anchor_b = &anchor_bayer;
                let anchor_c = &anchor_cw;
                let cur_b = &cur_bayer;
                let cur_c = &cur_cw;
                scope.spawn(move || {
                    for (lcy, cy) in (cy0..cy1).enumerate() {
                        let c_src = cy * cells_x;
                        let c_dst = lcy * cells_x;
                        let r0_src = 2 * cy * width;
                        let r1_src = (2 * cy + 1) * width;
                        let r0_dst = 2 * lcy * width;
                        let r1_dst = (2 * lcy + 1) * width;
                        for cx in 0..cells_x {
                            let cw = cur_c.data[c_src + cx];
                            let acw = anchor_c.data[c_src + cx];
                            if cw <= 0.0 || acw == 0.0 {
                                if cw < 0.0 {
                                    m_chunk[c_dst + cx] += 1.0;
                                }
                                continue;
                            }
                            let x0 = 2 * cx;
                            let x1 = x0 + 1;
                            let c00 = cur_b.data[r0_src + x0];
                            let c10 = cur_b.data[r0_src + x1];
                            let c01 = cur_b.data[r1_src + x0];
                            let c11 = cur_b.data[r1_src + x1];
                            let mean_c = 0.25 * (c00 + c10 + c01 + c11);

                            let mut anchor_gate = 1.0;
                            let mut mean_a = mean_c;
                            if acw > 0.0 {
                                let t_a = (acw / 0.15).clamp(0.0, 1.0);
                                anchor_gate = t_a * t_a * (3.0 - 2.0 * t_a);
                                let a00 = anchor_b.data[r0_src + x0];
                                let a10 = anchor_b.data[r0_src + x1];
                                let a01 = anchor_b.data[r1_src + x0];
                                let a11 = anchor_b.data[r1_src + x1];
                                mean_a = 0.25 * (a00 + a10 + a01 + a11);
                            } else if w_chunk[c_dst + cx] > 0.0 {
                                // The anchor has no data here: what the group
                                // holds so far stands in for it.
                                mean_a = 0.25
                                    * (a_chunk[r0_dst + x0]
                                        + a_chunk[r0_dst + x1]
                                        + a_chunk[r1_dst + x0]
                                        + a_chunk[r1_dst + x1])
                                    / w_chunk[c_dst + cx];
                            }
                            cs_chunk[c_dst + cx] += cw * anchor_gate;
                            // Always motion-check against the anchor, smoothly gate
                            // out non-anchor frames where the anchor itself clipped
                            // (preventing both truncated-Gaussian bias and ghosts
                            // inside bright moving flashes), and cut Cauchy tails to 0.
                            let diff = (mean_c - mean_a).abs();
                            let sigma =
                                raw_sigma(mean_a, group_gain) * std::f32::consts::FRAC_1_SQRT_2;
                            let ratio = diff / (3.2 * sigma).max(1.0);
                            let r2 = ratio * ratio;
                            let raw_w = 1.0 / (1.0 + r2 * r2);
                            let w_motion = ((raw_w - 0.05) / 0.95).max(0.0);
                            let w_total = cw * w_motion * anchor_gate;
                            w_chunk[c_dst + cx] += w_total;
                            a_chunk[r0_dst + x0] += c00 * w_total;
                            a_chunk[r0_dst + x1] += c10 * w_total;
                            a_chunk[r1_dst + x0] += c01 * w_total;
                            a_chunk[r1_dst + x1] += c11 * w_total;
                        }
                    }
                });
            }
        });
    }

    // Normalize accumulated group sum into mean ADU per pixel.
    let inv_n = 1.0 / merged_frames as f32;
    for cy in 0..cells_y {
        let c_row = cy * cells_x;
        let r0 = 2 * cy * width;
        let r1 = (2 * cy + 1) * width;
        for cx in 0..cells_x {
            let w = weight.data[c_row + cx];
            let without = missed.data[c_row + cx];
            if without > 0.0 {
                // Only the frames with data here can say that it clipped.
                let seen = merged_frames as f32 - without;
                let clip = &mut clip_sum.data[c_row + cx];
                *clip = if seen > 0.0 { *clip / seen } else { 1.0 };
            } else {
                clip_sum.data[c_row + cx] *= inv_n;
            }
            if w > 1e-6 {
                let inv = 1.0 / w;
                accum.data[r0 + 2 * cx] *= inv;
                accum.data[r0 + 2 * cx + 1] *= inv;
                accum.data[r1 + 2 * cx] *= inv;
                accum.data[r1 + 2 * cx + 1] *= inv;
            }
        }
    }
    (accum, weight, clip_sum)
}

/// Same-color Bayer bad-pixel correction + bilinear 17x13 lens shading.
/// Runs in place on the merged linear radiance mosaic.
fn bpc_and_shading(mosaic: &mut Plane, camera: &Camera, rendering: &Rendering, sigma_floor: f32) {
    let (width, height) = (mosaic.width, mosaic.height);
    let (cells_x, cells_y) = (width / 2, height / 2);
    let cell = camera.bayer.cell();
    let mut channel_of = [[1usize; 2]; 2];
    channel_of[cell[0].1][cell[0].0] = 0;
    channel_of[cell[3].1][cell[3].0] = 2;

    let src = if width >= 8 && height >= 8 {
        Some(mosaic.data.clone())
    } else {
        None
    };

    let workers = worker_count(height);
    let rows_per = height.div_ceil(workers);
    std::thread::scope(|scope| {
        let mut rest = mosaic.data.as_mut_slice();
        let src_ref = src.as_deref();
        for w in 0..workers {
            let y0 = w * rows_per;
            if y0 >= height {
                break;
            }
            let y1 = (y0 + rows_per).min(height);
            let (chunk, next) = rest.split_at_mut((y1 - y0) * width);
            rest = next;
            scope.spawn(move || {
                let mut shader = Shader::new(cells_x);
                for (ly, y) in (y0..y1).enumerate() {
                    shader.row(&rendering.shading, y / 2, cells_y);
                    let row_out = &mut chunk[ly * width..][..width];
                    let ch_row = channel_of[y & 1];
                    if let Some(s) = src_ref {
                        let ym2 = fold(y as isize - 2, height) * width;
                        let yc = y * width;
                        let yp2 = fold(y as isize + 2, height) * width;
                        for (x, out) in row_out.iter_mut().enumerate() {
                            let xm2 = fold(x as isize - 2, width);
                            let xp2 = fold(x as isize + 2, width);
                            let n0 = s[ym2 + xm2];
                            let n1 = s[ym2 + x];
                            let n2 = s[ym2 + xp2];
                            let n3 = s[yc + xm2];
                            let n4 = s[yc + xp2];
                            let n5 = s[yp2 + xm2];
                            let n6 = s[yp2 + x];
                            let n7 = s[yp2 + xp2];
                            let min_n = n0.min(n1).min(n2).min(n3).min(n4).min(n5).min(n6).min(n7);
                            let max_n = n0.max(n1).max(n2).max(n3).max(n4).max(n5).max(n6).max(n7);
                            let val = s[yc + x];
                            let spread = max_n - min_n;
                            let tol_hi = (0.40 * max_n.abs())
                                .max(1.1 * spread)
                                .max(5.5 * sigma_floor);
                            let tol_lo = (0.40 * min_n.abs())
                                .max(1.1 * spread)
                                .max(5.5 * sigma_floor);
                            let clean = if val > max_n + tol_hi {
                                max_n
                            } else if val < min_n - tol_lo
                                && val < 0.35 * min_n
                                && spread < 0.55 * max_n.max(1e-6)
                            {
                                min_n
                            } else {
                                val
                            };
                            let gain = shader.at(x / 2)[ch_row[x & 1]];
                            *out = clean * gain;
                        }
                    } else {
                        for (x, out) in row_out.iter_mut().enumerate() {
                            let gain = shader.at(x / 2)[ch_row[x & 1]];
                            *out *= gain;
                        }
                    }
                }
            });
        }
    });
}

/// Edge-directed Hamilton-Adams demosaic:
/// 1. Directional gradient-weighted green reconstruction at R and B sites.
/// 2. Smooth color-difference (R - G, B - G) interpolation with diagonal
///    edge directionality at R/B sites.
fn demosaic_edge_directed(mosaic: &Plane, cell: [(usize, usize); 4]) -> Rgb {
    let (width, height) = (mosaic.width, mosaic.height);
    let mut colour_of = [[1usize; 2]; 2];
    colour_of[cell[0].1][cell[0].0] = 0;
    colour_of[cell[3].1][cell[3].0] = 2;
    let red_row = cell[0].1;

    // Pass 1: reconstruct full-resolution Green plane.
    let mut green = Plane::new(width, height);
    let workers = worker_count(height);
    let rows_per = height.div_ceil(workers);
    std::thread::scope(|scope| {
        let mut g_rest = green.data.as_mut_slice();
        for w in 0..workers {
            let y0 = w * rows_per;
            if y0 >= height {
                break;
            }
            let y1 = (y0 + rows_per).min(height);
            let (g_chunk, g_next) = g_rest.split_at_mut((y1 - y0) * width);
            g_rest = g_next;
            scope.spawn(move || {
                for (ly, y) in (y0..y1).enumerate() {
                    let ym2 = fold(y as isize - 2, height) * width;
                    let ym1 = fold(y as isize - 1, height) * width;
                    let yc = y * width;
                    let yp1 = fold(y as isize + 1, height) * width;
                    let yp2 = fold(y as isize + 2, height) * width;
                    let out_row = &mut g_chunk[ly * width..][..width];
                    for (x, out) in out_row.iter_mut().enumerate() {
                        if colour_of[y & 1][x & 1] == 1 {
                            *out = mosaic.data[yc + x].max(0.0);
                            continue;
                        }
                        let xm2 = fold(x as isize - 2, width);
                        let xm1 = fold(x as isize - 1, width);
                        let xp1 = fold(x as isize + 1, width);
                        let xp2 = fold(x as isize + 2, width);

                        let c = mosaic.data[yc + x];
                        let gl = mosaic.data[yc + xm1];
                        let gr = mosaic.data[yc + xp1];
                        let gu = mosaic.data[ym1 + x];
                        let gd = mosaic.data[yp1 + x];
                        let cll = mosaic.data[yc + xm2];
                        let crr = mosaic.data[yc + xp2];
                        let cuu = mosaic.data[ym2 + x];
                        let cdd = mosaic.data[yp2 + x];

                        let lap_h = 2.0 * c - cll - crr;
                        let lap_v = 2.0 * c - cuu - cdd;
                        let dh = (gl - gr).abs() + lap_h.abs() + 1e-6;
                        let dv = (gu - gd).abs() + lap_v.abs() + 1e-6;
                        let gh = 0.5 * (gl + gr) + 0.25 * lap_h;
                        let gv = 0.5 * (gu + gd) + 0.25 * lap_v;
                        let wh = (dv * dv) / (dh * dh + dv * dv);
                        let g_est = wh * gh + (1.0 - wh) * gv;
                        let g_hi = gl.max(gr).max(gu).max(gd) * 1.05 + 1e-5;
                        let g_lo = gl.min(gr).min(gu).min(gd) * 0.95;
                        *out = g_est.clamp(g_lo.max(0.0), g_hi.max(0.0));
                    }
                }
            });
        }
    });

    // Pass 2: reconstruct R and B via colour-difference (R - G, B - G).
    let mut red = Plane::new(width, height);
    let mut blue = Plane::new(width, height);
    std::thread::scope(|scope| {
        let mut r_rest = red.data.as_mut_slice();
        let mut b_rest = blue.data.as_mut_slice();
        let green_ref = &green;
        for w in 0..workers {
            let y0 = w * rows_per;
            if y0 >= height {
                break;
            }
            let y1 = (y0 + rows_per).min(height);
            let len = (y1 - y0) * width;
            let (r_chunk, r_next) = r_rest.split_at_mut(len);
            let (b_chunk, b_next) = b_rest.split_at_mut(len);
            r_rest = r_next;
            b_rest = b_next;
            scope.spawn(move || {
                for (ly, y) in (y0..y1).enumerate() {
                    let ym1 = fold(y as isize - 1, height) * width;
                    let yc = y * width;
                    let yp1 = fold(y as isize + 1, height) * width;
                    let base = ly * width;
                    for x in 0..width {
                        let xm1 = fold(x as isize - 1, width);
                        let xp1 = fold(x as isize + 1, width);
                        let gc = green_ref.data[yc + x];
                        let (r, b) = match colour_of[y & 1][x & 1] {
                            0 => {
                                // R site: R known, B from diagonal colour differences.
                                let r_val = mosaic.data[yc + x];
                                let b_tl = mosaic.data[ym1 + xm1];
                                let b_tr = mosaic.data[ym1 + xp1];
                                let b_bl = mosaic.data[yp1 + xm1];
                                let b_br = mosaic.data[yp1 + xp1];
                                let g_tl = green_ref.data[ym1 + xm1];
                                let g_tr = green_ref.data[ym1 + xp1];
                                let g_bl = green_ref.data[yp1 + xm1];
                                let g_br = green_ref.data[yp1 + xp1];
                                let d1 =
                                    (b_tl - b_br).abs() + (g_tl - 2.0 * gc + g_br).abs() + 1e-6;
                                let d2 =
                                    (b_tr - b_bl).abs() + (g_tr - 2.0 * gc + g_bl).abs() + 1e-6;
                                let w1 = (d2 * d2) / (d1 * d1 + d2 * d2);
                                let db1 = 0.5 * ((b_tl - g_tl) + (b_br - g_br));
                                let db2 = 0.5 * ((b_tr - g_tr) + (b_bl - g_bl));
                                let b_val = gc + w1 * db1 + (1.0 - w1) * db2;
                                (r_val, b_val)
                            }
                            2 => {
                                // B site: B known, R from diagonal colour differences.
                                let b_val = mosaic.data[yc + x];
                                let r_tl = mosaic.data[ym1 + xm1];
                                let r_tr = mosaic.data[ym1 + xp1];
                                let r_bl = mosaic.data[yp1 + xm1];
                                let r_br = mosaic.data[yp1 + xp1];
                                let g_tl = green_ref.data[ym1 + xm1];
                                let g_tr = green_ref.data[ym1 + xp1];
                                let g_bl = green_ref.data[yp1 + xm1];
                                let g_br = green_ref.data[yp1 + xp1];
                                let d1 =
                                    (r_tl - r_br).abs() + (g_tl - 2.0 * gc + g_br).abs() + 1e-6;
                                let d2 =
                                    (r_tr - r_bl).abs() + (g_tr - 2.0 * gc + g_bl).abs() + 1e-6;
                                let w1 = (d2 * d2) / (d1 * d1 + d2 * d2);
                                let dr1 = 0.5 * ((r_tl - g_tl) + (r_br - g_br));
                                let dr2 = 0.5 * ((r_tr - g_tr) + (r_bl - g_bl));
                                let r_val = gc + w1 * dr1 + (1.0 - w1) * dr2;
                                (r_val, b_val)
                            }
                            _ => {
                                // G site: interpolate along row and column in colour-difference space.
                                let dh_diff = 0.5
                                    * ((mosaic.data[yc + xm1] - green_ref.data[yc + xm1])
                                        + (mosaic.data[yc + xp1] - green_ref.data[yc + xp1]));
                                let dv_diff = 0.5
                                    * ((mosaic.data[ym1 + x] - green_ref.data[ym1 + x])
                                        + (mosaic.data[yp1 + x] - green_ref.data[yp1 + x]));
                                if (y & 1) == red_row {
                                    (gc + dh_diff, gc + dv_diff)
                                } else {
                                    (gc + dv_diff, gc + dh_diff)
                                }
                            }
                        };
                        r_chunk[base + x] = r.max(0.0);
                        b_chunk[base + x] = b.max(0.0);
                    }
                }
            });
        }
    });

    [red, green, blue]
}

/// Reconstructs partially clipped highlight channels from unclipped sibling
/// channels in white-balanced linear RGB space before digital lift, preventing
/// magenta highlights when green saturates before red/blue while preserving
/// saturated coloured lights.
#[inline]
fn reconstruct_highlights(mut r: f32, mut g: f32, mut b: f32, sat: [f32; 3]) -> [f32; 3] {
    let cr = ((r - 0.86 * sat[0]) / (0.14 * sat[0]).max(1e-4)).clamp(0.0, 1.0);
    let cg = ((g - 0.86 * sat[1]) / (0.14 * sat[1]).max(1e-4)).clamp(0.0, 1.0);
    let cb = ((b - 0.86 * sat[2]) / (0.14 * sat[2]).max(1e-4)).clamp(0.0, 1.0);
    let max_c = cr.max(cg).max(cb);
    let min_c = cr.min(cg).min(cb);
    if max_c > 0.0 && min_c < 0.99 {
        let mut held_max = 0.0f32;
        let mut held_min = f32::MAX;
        let mut held_any = false;
        for (v, c) in [(r, cr), (g, cg), (b, cb)] {
            if c < 0.95 {
                held_max = held_max.max(v);
                held_min = held_min.min(v);
                held_any = true;
            }
        }
        if held_any && held_max > 1e-5 {
            let ratio = (held_min / held_max).clamp(0.0, 1.0);
            let t_n = ((ratio - 0.25) / 0.40).clamp(0.0, 1.0);
            let neutral = t_n * t_n * (3.0 - 2.0 * t_n);
            let target = held_min + (held_max - held_min) * (0.5 + 0.5 * neutral);
            if cr > 0.0 && target > r {
                r += (target - r) * cr;
            }
            if cg > 0.0 && target > g {
                g += (target - g) * cg;
            }
            if cb > 0.0 && target > b {
                b += (target - b) * cb;
            }
        }
    }
    [r, g, b]
}

/// Applies white balance, per-channel highlight color reconstruction, exposure
/// scaling, and digital gain lift in place.
fn apply_wb_and_lift(rgb: &mut Rgb, wb: [f32; 3], scale: f32, digital: f32, sat: [f32; 3]) {
    let [wr, wg, wb_g] = wb;
    let width = rgb[0].width;
    let height = rgb[0].height;
    let workers = worker_count(height);
    let rows_per = height.div_ceil(workers);
    let [r_plane, g_plane, b_plane] = rgb;
    std::thread::scope(|scope| {
        let mut r_rest = r_plane.data.as_mut_slice();
        let mut g_rest = g_plane.data.as_mut_slice();
        let mut b_rest = b_plane.data.as_mut_slice();
        for w in 0..workers {
            let y0 = w * rows_per;
            if y0 >= height {
                break;
            }
            let y1 = (y0 + rows_per).min(height);
            let len = (y1 - y0) * width;
            let (rc, rn) = r_rest.split_at_mut(len);
            let (gc, gn) = g_rest.split_at_mut(len);
            let (bc, bn) = b_rest.split_at_mut(len);
            r_rest = rn;
            g_rest = gn;
            b_rest = bn;
            scope.spawn(move || {
                for i in 0..len {
                    let [r, g, b] = reconstruct_highlights(
                        rc[i] * wr * scale,
                        gc[i] * wg * scale,
                        bc[i] * wb_g * scale,
                        sat,
                    );
                    let peak = r.max(g).max(b);
                    let lg = photo_lift_gain(peak, digital);
                    rc[i] = r.max(0.0) * lg;
                    gc[i] = g.max(0.0) * lg;
                    bc[i] = b.max(0.0) * lg;
                }
            });
        }
    });
}

/// Variance-stabilized edge-preserving a-trous bilateral chroma & luma denoise.
/// Transforms linear RGB -> sqrt(RGB) -> orthogonal Y/Co/Cg, runs 2 a-trous
/// passes (strides 1 and 2) on chroma guided by luma edges (and a gentle
/// pass-1 luma bilateral when gain is high), then inverts back to linear RGB.
fn denoise_rgb(rgb: &mut Rgb, noise: &NoiseProfile) {
    let width = rgb[0].width;
    let height = rgb[0].height;
    if width < 8
        || height < 8
        || (noise.chroma_blend <= 0.01
            && noise.luma_blend <= 0.01
            && noise.luma_blend_pass2 <= 0.01)
    {
        return;
    }

    let len = width * height;
    let mut y_buf = vec![0.0f32; len];
    let mut co_buf = vec![0.0f32; len];
    let mut cg_buf = vec![0.0f32; len];

    // Forward transform: linear RGB -> sqrt(RGB) -> Y, Co, Cg.
    let workers = worker_count(height);
    let rows_per = height.div_ceil(workers);
    {
        let r_src = &rgb[0].data;
        let g_src = &rgb[1].data;
        let b_src = &rgb[2].data;
        std::thread::scope(|scope| {
            let mut y_rest = y_buf.as_mut_slice();
            let mut co_rest = co_buf.as_mut_slice();
            let mut cg_rest = cg_buf.as_mut_slice();
            for w in 0..workers {
                let y0 = w * rows_per;
                if y0 >= height {
                    break;
                }
                let y1 = (y0 + rows_per).min(height);
                let chunk_len = (y1 - y0) * width;
                let base = y0 * width;
                let (yc, yn) = y_rest.split_at_mut(chunk_len);
                let (coc, con) = co_rest.split_at_mut(chunk_len);
                let (cgc, cgn) = cg_rest.split_at_mut(chunk_len);
                y_rest = yn;
                co_rest = con;
                cg_rest = cgn;
                scope.spawn(move || {
                    for i in 0..chunk_len {
                        let sr = r_src[base + i].max(0.0).sqrt();
                        let sg = g_src[base + i].max(0.0).sqrt();
                        let sb = b_src[base + i].max(0.0).sqrt();
                        yc[i] = 0.25 * sr + 0.5 * sg + 0.25 * sb;
                        coc[i] = sr - sb;
                        cgc[i] = sg - 0.5 * (sr + sb);
                    }
                });
            }
        });
    }

    let mut y_next = vec![0.0f32; len];
    let mut co_next = vec![0.0f32; len];
    let mut cg_next = vec![0.0f32; len];

    // Multi-scale a-trous passes: strides 1 and 2 at normal ISO, extending to
    // strides 4 and 8 (31x31 px edge-preserving receptive field) at high ISO
    // to clear large low-frequency chroma blotches without softening edges.
    let mut passes: Vec<(isize, f32, f32, bool)> = Vec::with_capacity(4);
    if noise.coarse_chroma_passes {
        passes.push((1, noise.luma_blend, 1.0, false));
        passes.push((2, noise.luma_blend_pass2, 1.0, false));
        passes.push((4, noise.luma_blend_pass3, 1.25, false));
        passes.push((8, 0.0, 1.45, true));
    } else {
        passes.push((1, noise.luma_blend, 1.0, false));
        passes.push((2, noise.luma_blend_pass2, 1.0, true));
    }
    let spatial: [f32; 9] = [0.25, 0.5, 0.25, 0.5, 1.0, 0.5, 0.25, 0.5, 0.25];
    let inv_2syg2 = 0.5 / (noise.sigma_luma_guide * noise.sigma_luma_guide);
    let inv_2sy2 = 0.5 / (noise.sigma_luma * noise.sigma_luma);

    for (stride, luma_blend, chroma_scale, is_final) in passes {
        let sc = noise.sigma_chroma * chroma_scale;
        let inv_2sc2 = 0.5 / (sc * sc);
        let do_luma = luma_blend > 0.01;
        std::thread::scope(|scope| {
            let y_in = y_buf.as_slice();
            let co_in = co_buf.as_slice();
            let cg_in = cg_buf.as_slice();
            let mut y_out_rest = y_next.as_mut_slice();
            let mut co_out_rest = co_next.as_mut_slice();
            let mut cg_out_rest = cg_next.as_mut_slice();
            for w in 0..workers {
                let y0 = w * rows_per;
                if y0 >= height {
                    break;
                }
                let y1 = (y0 + rows_per).min(height);
                let chunk_len = (y1 - y0) * width;
                let (yo, yn) = y_out_rest.split_at_mut(chunk_len);
                let (coo, con) = co_out_rest.split_at_mut(chunk_len);
                let (cgo, cgn) = cg_out_rest.split_at_mut(chunk_len);
                y_out_rest = yn;
                co_out_rest = con;
                cg_out_rest = cgn;
                scope.spawn(move || {
                    let h_max = height as isize - 1;
                    let w_max = width as isize - 1;
                    for (ly, y) in (y0..y1).enumerate() {
                        let yi = y as isize;
                        let rows = [
                            (yi - stride).clamp(0, h_max) as usize * width,
                            y * width,
                            (yi + stride).clamp(0, h_max) as usize * width,
                        ];
                        let out_row = ly * width;
                        let src_row = y * width;
                        for x in 0..width {
                            let xi = x as isize;
                            let cols = [
                                (xi - stride).clamp(0, w_max) as usize,
                                x,
                                (xi + stride).clamp(0, w_max) as usize,
                            ];
                            let y_c = y_in[src_row + x];
                            let co_c = co_in[src_row + x];
                            let cg_c = cg_in[src_row + x];

                            let mut sum_co = 0.0f32;
                            let mut sum_cg = 0.0f32;
                            let mut sum_wc = 0.0f32;
                            let mut sum_y = 0.0f32;
                            let mut sum_wy = 0.0f32;
                            let mut max_ny = y_c;

                            let mut k = 0;
                            for &nr in &rows {
                                for &nc in &cols {
                                    let sw = spatial[k];
                                    k += 1;
                                    let idx = nr + nc;
                                    let ny = y_in[idx];
                                    max_ny = max_ny.max(ny);
                                    let dy = ny - y_c;
                                    let dco = co_in[idx] - co_c;
                                    let dcg = cg_in[idx] - cg_c;
                                    let dy2 = dy * dy;
                                    let dc2 = dco * dco + dcg * dcg;
                                    let wc = sw * (-(dy2 * inv_2syg2 + dc2 * inv_2sc2)).exp();
                                    sum_co += co_in[idx] * wc;
                                    sum_cg += cg_in[idx] * wc;
                                    sum_wc += wc;
                                    if do_luma {
                                        let wy = sw * (-(dy2 * inv_2sy2)).exp();
                                        sum_y += ny * wy;
                                        sum_wy += wy;
                                    }
                                }
                            }
                            let filt_co = sum_co / sum_wc.max(1e-6);
                            let filt_cg = sum_cg / sum_wc.max(1e-6);
                            let mut out_co = co_c + (filt_co - co_c) * noise.chroma_blend;
                            let mut out_cg = cg_c + (filt_cg - cg_c) * noise.chroma_blend;
                            let out_y = if do_luma {
                                let filt_y = sum_y / sum_wy.max(1e-6);
                                y_c + (filt_y - y_c) * luma_blend
                            } else {
                                y_c
                            };
                            // Backlit purple-fringe (axial CA) suppression strictly gated
                            // to steep high-brightness highlight borders so genuine purple
                            // subjects in normal light stay untouched.
                            if is_final
                                && out_cg < -0.04
                                && max_ny > 0.78
                                && (max_ny - out_y) > 0.22
                            {
                                let purity = (1.0 - out_co.abs() / (-out_cg * 1.6).max(1e-4))
                                    .clamp(0.0, 1.0);
                                let edge_str = ((max_ny - out_y - 0.22) / 0.35).clamp(0.0, 1.0);
                                let hi_str = ((max_ny - 0.78) / 0.25).clamp(0.0, 1.0);
                                out_cg *= 1.0 - 0.65 * purity * edge_str * hi_str;
                            }
                            if is_final && noise.shadow_chroma_floor > 0.001 {
                                let t = (out_y / noise.shadow_chroma_floor).clamp(0.0, 1.0);
                                let min_keep = noise.shadow_chroma_min_keep;
                                let keep = min_keep + (1.0 - min_keep) * (t * t * (3.0 - 2.0 * t));
                                out_co *= keep;
                                out_cg *= keep;
                            }
                            coo[out_row + x] = out_co;
                            cgo[out_row + x] = out_cg;
                            yo[out_row + x] = out_y;
                        }
                    }
                });
            }
        });
        std::mem::swap(&mut y_buf, &mut y_next);
        std::mem::swap(&mut co_buf, &mut co_next);
        std::mem::swap(&mut cg_buf, &mut cg_next);
    }

    // Inverse transform: Y, Co, Cg -> sqrt(RGB) -> linear RGB.
    let [r_plane, g_plane, b_plane] = rgb;
    std::thread::scope(|scope| {
        let mut r_rest = r_plane.data.as_mut_slice();
        let mut g_rest = g_plane.data.as_mut_slice();
        let mut b_rest = b_plane.data.as_mut_slice();
        let y_src = y_buf.as_slice();
        let co_src = co_buf.as_slice();
        let cg_src = cg_buf.as_slice();
        for w in 0..workers {
            let y0 = w * rows_per;
            if y0 >= height {
                break;
            }
            let y1 = (y0 + rows_per).min(height);
            let chunk_len = (y1 - y0) * width;
            let base = y0 * width;
            let (rc, rn) = r_rest.split_at_mut(chunk_len);
            let (gc, gn) = g_rest.split_at_mut(chunk_len);
            let (bc, bn) = b_rest.split_at_mut(chunk_len);
            r_rest = rn;
            g_rest = gn;
            b_rest = bn;
            scope.spawn(move || {
                for i in 0..chunk_len {
                    let y = y_src[base + i];
                    let co = co_src[base + i];
                    let cg = cg_src[base + i];
                    let t = y - 0.5 * cg;
                    let sr = (t + 0.5 * co).max(0.0);
                    let sg = (y + 0.5 * cg).max(0.0);
                    let sb = (t - 0.5 * co).max(0.0);
                    rc[i] = sr * sr;
                    gc[i] = sg * sg;
                    bc[i] = sb * sb;
                }
            });
        }
    });
}

/// Fast separable box filter of radius `r` on a small 2D plane.
fn box_filter(src: &Plane, r: usize) -> Plane {
    let (w, h) = (src.width, src.height);
    let mut tmp = Plane::new(w, h);
    let mut out = Plane::new(w, h);
    let r = r.max(1);
    let diam = (2 * r + 1) as f32;

    // Horizontal pass with sliding window.
    for y in 0..h {
        let row = y * w;
        let mut acc = 0.0f32;
        for dx in -(r as isize)..=(r as isize) {
            let sx = dx.clamp(0, w as isize - 1) as usize;
            acc += src.data[row + sx];
        }
        tmp.data[row] = acc / diam;
        for x in 1..w {
            let add_x = (x + r).min(w - 1);
            let sub_x = x.saturating_sub(r + 1);
            acc += src.data[row + add_x] - src.data[row + sub_x];
            tmp.data[row + x] = acc / diam;
        }
    }

    // Vertical pass with sliding window.
    for x in 0..w {
        let mut acc = 0.0f32;
        for dy in -(r as isize)..=(r as isize) {
            let sy = dy.clamp(0, h as isize - 1) as usize;
            acc += tmp.data[sy * w + x];
        }
        out.data[x] = acc / diam;
        for y in 1..h {
            let add_y = (y + r).min(h - 1);
            let sub_y = y.saturating_sub(r + 1);
            acc += tmp.data[add_y * w + x] - tmp.data[sub_y * w + x];
            out.data[y * w + x] = acc / diam;
        }
    }
    out
}

/// Halo-free guided-filter local tone mapping on linear white-balanced RGB.
/// For tiny images (< 64 px), falls back to the monotonic `dro_scale` when
/// `dro` is set.
fn apply_local_tone_map(
    rgb: &mut Rgb,
    dro: bool,
    brighten: bool,
    eff_iso: f32,
    multi_exposure: bool,
) {
    let width = rgb[0].width;
    let height = rgb[0].height;
    if width < 64 || height < 64 {
        if dro {
            for i in 0..width * height {
                let lum =
                    (0.2126 * rgb[0].data[i] + 0.7152 * rgb[1].data[i] + 0.0722 * rgb[2].data[i])
                        .max(0.0);
                let gain = dro_scale(lum);
                rgb[0].data[i] *= gain;
                rgb[1].data[i] *= gain;
                rgb[2].data[i] *= gain;
            }
        }
        return;
    }

    // Build 4x downsampled log2 luminance plane and 256-bin scene histogram.
    let ds = 4usize;
    let dw = (width / ds).max(1);
    let dh = (height / ds).max(1);
    let mut l_ds = Plane::new(dw, dh);
    let mut hist = [0u32; 256];
    let hist_scale = 255.0 / (LTM_HIST_MAX - LTM_HIST_MIN);
    for dy in 0..dh {
        let y0 = dy * ds;
        let y1 = (y0 + ds).min(height);
        for dx in 0..dw {
            let x0 = dx * ds;
            let x1 = (x0 + ds).min(width);
            let mut sum = 0.0f32;
            let mut cnt = 0u32;
            for y in y0..y1 {
                let row = y * width;
                for x in x0..x1 {
                    let i = row + x;
                    let lum = (0.2126 * rgb[0].data[i]
                        + 0.7152 * rgb[1].data[i]
                        + 0.0722 * rgb[2].data[i])
                        .max(1e-4);
                    sum += lum.log2();
                    cnt += 1;
                }
            }
            let l_val = sum / cnt as f32;
            l_ds.data[dy * dw + dx] = l_val;
            let bin = ((l_val - LTM_HIST_MIN) * hist_scale)
                .round()
                .clamp(0.0, 255.0) as usize;
            hist[bin] += 1;
        }
    }

    let params = LtmParams::from_histogram(&hist, dro, brighten, eff_iso, multi_exposure);
    if !params.enabled {
        return;
    }

    // Fast guided filter on the 4x downsampled log2 luminance grid.
    let radius = (dw.min(dh) / 24).clamp(4, 24);
    let mut l_sq = Plane::new(dw, dh);
    for (o, &v) in l_sq.data.iter_mut().zip(&l_ds.data) {
        *o = v * v;
    }
    let mean_i = box_filter(&l_ds, radius);
    let mean_ii = box_filter(&l_sq, radius);
    let mut a = Plane::new(dw, dh);
    let mut b = Plane::new(dw, dh);
    for i in 0..dw * dh {
        let mi = mean_i.data[i];
        let var = (mean_ii.data[i] - mi * mi).max(0.0);
        let ai = var / (var + GUIDED_EPS);
        a.data[i] = ai;
        b.data[i] = mi - ai * mi;
    }
    let mean_a = box_filter(&a, radius);
    let mean_b = box_filter(&b, radius);

    // Apply base/detail compression at full resolution in parallel.
    let workers = worker_count(height);
    let rows_per = height.div_ceil(workers);
    let [r_plane, g_plane, b_plane] = rgb;
    std::thread::scope(|scope| {
        let mut r_rest = r_plane.data.as_mut_slice();
        let mut g_rest = g_plane.data.as_mut_slice();
        let mut b_rest = b_plane.data.as_mut_slice();
        let ma = &mean_a;
        let mb = &mean_b;
        for w in 0..workers {
            let y0 = w * rows_per;
            if y0 >= height {
                break;
            }
            let y1 = (y0 + rows_per).min(height);
            let chunk_len = (y1 - y0) * width;
            let (rc, rn) = r_rest.split_at_mut(chunk_len);
            let (gc, gn) = g_rest.split_at_mut(chunk_len);
            let (bc, bn) = b_rest.split_at_mut(chunk_len);
            r_rest = rn;
            g_rest = gn;
            b_rest = bn;
            scope.spawn(move || {
                for (ly, y) in (y0..y1).enumerate() {
                    let v = ((y as f32 + 0.5) / ds as f32 - 0.5).clamp(0.0, (dh - 1) as f32);
                    let ty = (v as usize).min(dh - 1);
                    let ty1 = (ty + 1).min(dh - 1);
                    let fy = v - ty as f32;
                    let row_base = ly * width;
                    for x in 0..width {
                        let u = ((x as f32 + 0.5) / ds as f32 - 0.5).clamp(0.0, (dw - 1) as f32);
                        let lx = (u as usize).min(dw - 1);
                        let lx1 = (lx + 1).min(dw - 1);
                        let fx = u - lx as f32;

                        let i00 = ty * dw + lx;
                        let i10 = ty * dw + lx1;
                        let i01 = ty1 * dw + lx;
                        let i11 = ty1 * dw + lx1;
                        let a_val = (ma.data[i00] * (1.0 - fx) + ma.data[i10] * fx) * (1.0 - fy)
                            + (ma.data[i01] * (1.0 - fx) + ma.data[i11] * fx) * fy;
                        let b_val = (mb.data[i00] * (1.0 - fx) + mb.data[i10] * fx) * (1.0 - fy)
                            + (mb.data[i01] * (1.0 - fx) + mb.data[i11] * fx) * fy;

                        let idx = row_base + x;
                        let r = rc[idx];
                        let g = gc[idx];
                        let bl = bc[idx];
                        let lum = (0.2126 * r + 0.7152 * g + 0.0722 * bl).max(1e-4);
                        let l_log = lum.log2();
                        let base_l = a_val * l_log + b_val;
                        let detail = l_log - base_l;
                        let detail_adj = detail * (1.0 + params.clarity / (1.0 + detail * detail));
                        let mapped_base = params.map_base(base_l);
                        let delta = (mapped_base + detail_adj - l_log).clamp(-3.2, 2.5);
                        let gain = delta.exp2();
                        rc[idx] = r * gain;
                        gc[idx] = g * gain;
                        bc[idx] = bl * gain;
                    }
                }
            });
        }
    });
}

/// Noise-gated halo-free luminance unsharp mask on a display sRGB image
/// (`width x height` packed RGB8).
fn sharpen_srgb(pixels: &mut [u8], width: usize, height: usize, noise: &NoiseProfile) {
    if width < 32 || height < 32 || noise.sharpen_amount <= 0.01 {
        return;
    }
    let len = width * height;
    let mut luma = vec![0.0f32; len];
    for (dst, px) in luma.iter_mut().zip(pixels.chunks_exact(3)) {
        *dst =
            (0.2126 * px[0] as f32 + 0.7152 * px[1] as f32 + 0.0722 * px[2] as f32) * (1.0 / 255.0);
    }

    let amount = noise.sharpen_amount;
    let coring = noise.sharpen_coring;
    let max_delta = 0.075f32;
    let workers = worker_count(height);
    let rows_per = height.div_ceil(workers);
    std::thread::scope(|scope| {
        let mut rest = pixels;
        let luma_ref = luma.as_slice();
        for w in 0..workers {
            let y0 = w * rows_per;
            if y0 >= height {
                break;
            }
            let y1 = (y0 + rows_per).min(height);
            let (chunk, next) = rest.split_at_mut((y1 - y0) * width * 3);
            rest = next;
            scope.spawn(move || {
                for (ly, y) in (y0..y1).enumerate() {
                    let ym = y.saturating_sub(1) * width;
                    let yc = y * width;
                    let yp = (y + 1).min(height - 1) * width;
                    let out_row = ly * width * 3;
                    for x in 0..width {
                        let xm = x.saturating_sub(1);
                        let xp = (x + 1).min(width - 1);
                        let l00 = luma_ref[ym + xm];
                        let l10 = luma_ref[ym + x];
                        let l20 = luma_ref[ym + xp];
                        let l01 = luma_ref[yc + xm];
                        let lc = luma_ref[yc + x];
                        let l21 = luma_ref[yc + xp];
                        let l02 = luma_ref[yp + xm];
                        let l12 = luma_ref[yp + x];
                        let l22 = luma_ref[yp + xp];
                        let blur = (l00
                            + 2.0 * l10
                            + l20
                            + 2.0 * l01
                            + 4.0 * lc
                            + 2.0 * l21
                            + l02
                            + 2.0 * l12
                            + l22)
                            * (1.0 / 16.0);
                        let hp = lc - blur;
                        let mag = hp.abs();
                        if mag <= coring {
                            continue;
                        }
                        let min_l = l00
                            .min(l10)
                            .min(l20)
                            .min(l01)
                            .min(lc)
                            .min(l21)
                            .min(l02)
                            .min(l12)
                            .min(l22);
                        let max_l = l00
                            .max(l10)
                            .max(l20)
                            .max(l01)
                            .max(lc)
                            .max(l21)
                            .max(l02)
                            .max(l12)
                            .max(l22);
                        let cored = hp.signum() * (mag - coring);
                        let raw_d = (cored * amount).clamp(-max_delta, max_delta);
                        let target_l =
                            (lc + raw_d).clamp((min_l - 0.015).max(0.0), (max_l + 0.015).min(1.0));
                        let delta = (target_l - lc) * 255.0;
                        let p = out_row + x * 3;
                        chunk[p] = (chunk[p] as f32 + delta).round().clamp(0.0, 255.0) as u8;
                        chunk[p + 1] =
                            (chunk[p + 1] as f32 + delta).round().clamp(0.0, 255.0) as u8;
                        chunk[p + 2] =
                            (chunk[p + 2] as f32 + delta).round().clamp(0.0, 255.0) as u8;
                    }
                }
            });
        }
    });
}

/// Runs the full CPU computational still-photo ISP and returns upright,
/// cropped/fitted RGB8 pixels plus `(width, height)`.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn develop_to_rgb_cpu(
    groups: &[Group],
    camera: &Camera,
    stride: usize,
    base: f32,
    digital: f32,
    zoom: f32,
    size: Option<(u32, u32)>,
    rendering: &Rendering,
    options: &DevelopOptions,
) -> std::io::Result<(Vec<u8>, usize, usize, std::time::Duration)> {
    develop_to_rgb_cpu_prepass(
        groups, camera, stride, base, digital, zoom, size, rendering, options, false,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn develop_to_rgb_cpu_prepass(
    groups: &[Group],
    camera: &Camera,
    stride: usize,
    base: f32,
    digital: f32,
    zoom: f32,
    size: Option<(u32, u32)>,
    rendering: &Rendering,
    options: &DevelopOptions,
    npu_prepass: bool,
) -> std::io::Result<(Vec<u8>, usize, usize, std::time::Duration)> {
    let total_frames: usize = groups.iter().map(|group| group.frames.len()).sum();
    if groups.is_empty() || total_frames == 0 {
        return Err(std::io::Error::other("no frames to develop"));
    }
    let started = std::time::Instant::now();
    let (width, height) = (camera.width as usize, camera.height as usize);
    let (cells_x, cells_y) = (width / 2, height / 2);
    let non_empty_groups = groups.iter().filter(|g| !g.frames.is_empty()).count();
    let multi_exposure = non_empty_groups > 1;

    let (mut mosaic, shortest_clipped, effective_frames, shortest_exp) = if groups.len() == 1
        && groups[0].frames.len() == 1
    {
        // Fast single-frame path: unpacks directly with smooth clip weighting.
        let group = &groups[0];
        let exposure = group.exposure.max(1e-6);
        let inv_exp = 1.0 / exposure;
        let level = (camera.clip - camera.black) * inv_exp;
        let tiles = TileField::uniform(cells_x, cells_y, (0, 0));
        let (mut bayer, cw) = unpack_aligned(&group.frames[0], stride, camera, &tiles);
        let mut short_clip = vec![0.0f32; cells_x * cells_y];
        for cy in 0..cells_y {
            let c_row = cy * cells_x;
            let r0 = 2 * cy * width;
            let r1 = (2 * cy + 1) * width;
            for cx in 0..cells_x {
                let w = cw.data[c_row + cx];
                short_clip[c_row + cx] = (1.0 - w).clamp(0.0, 1.0);
                if w <= 1e-4 {
                    bayer.data[r0 + 2 * cx] = level;
                    bayer.data[r0 + 2 * cx + 1] = level;
                    bayer.data[r1 + 2 * cx] = level;
                    bayer.data[r1 + 2 * cx + 1] = level;
                } else {
                    bayer.data[r0 + 2 * cx] *= inv_exp;
                    bayer.data[r0 + 2 * cx + 1] *= inv_exp;
                    bayer.data[r1 + 2 * cx] *= inv_exp;
                    bayer.data[r1 + 2 * cx + 1] *= inv_exp;
                }
            }
        }
        (bayer, short_clip, 1.0f32, exposure)
    } else {
        let levels = 5;
        let ref_group_idx = pick_ref_group(groups, base);
        let ref_group = &groups[ref_group_idx];
        let ref_guides: Vec<Plane> = ref_group
            .frames
            .iter()
            .map(|f| guide(&green_and_peak(f, stride, camera).0, ref_group.exposure))
            .collect();
        let ref_sharp_idx = sharpest_index(&ref_guides);
        let reference = pyramid(ref_guides[ref_sharp_idx].clone(), levels);

        // Merge the reference group first so we have a clean radiance baseline
        // for cascaded inter-group HDR ghost rejection.
        let ref_exp = ref_group.exposure.max(1e-6);
        let ref_clip_guide = (1.0 + (camera.clip - camera.black) * 0.90 * (1e4 / ref_exp)).ln();
        let ref_gain = estimate_group_gain(ref_group.exposure, base, options.sensor_gain);
        let (ref_mean, ref_weight, ref_clip) = merge_group(
            ref_group,
            stride,
            camera,
            &reference,
            ref_clip_guide,
            ref_gain,
            true,
            ref_sharp_idx,
        );

        let mut hdr_num = Plane::new(width, height);
        let mut hdr_w = vec![0.0f32; cells_x * cells_y];
        let mut hdr_cells = vec![0.0f32; cells_x * cells_y];
        let mut hdr_conf = vec![0.0f32; cells_x * cells_y];
        let ref_clip_level = (camera.clip - camera.black) / ref_exp;
        let mut hdr_ceil = vec![ref_clip_level; cells_x * cells_y];
        let mut short_clip = vec![0.0f32; cells_x * cells_y];
        let shortest = groups
            .iter()
            .filter(|g| !g.frames.is_empty())
            .map(|g| g.exposure)
            .fold(f32::MAX, f32::min);

        // Accumulate reference group into HDR radiance buffers.
        for cy in 0..cells_y {
            let c_row = cy * cells_x;
            let r0 = 2 * cy * width;
            let r1 = (2 * cy + 1) * width;
            for cx in 0..cells_x {
                let w_cells = ref_weight.data[c_row + cx];
                let rcw = ref_clip.data[c_row + cx];
                if w_cells > 1e-5 {
                    let w_rad = w_cells * ref_exp;
                    hdr_w[c_row + cx] += w_rad;
                    hdr_cells[c_row + cx] += w_cells;
                    hdr_conf[c_row + cx] = rcw;
                    // mean_adu / ref_exp * (w_cells * ref_exp) == mean_adu * w_cells
                    hdr_num.data[r0 + 2 * cx] += ref_mean.data[r0 + 2 * cx] * w_cells;
                    hdr_num.data[r0 + 2 * cx + 1] += ref_mean.data[r0 + 2 * cx + 1] * w_cells;
                    hdr_num.data[r1 + 2 * cx] += ref_mean.data[r1 + 2 * cx] * w_cells;
                    hdr_num.data[r1 + 2 * cx + 1] += ref_mean.data[r1 + 2 * cx + 1] * w_cells;
                }
            }
        }

        // Process remaining groups in descending exposure order (Long -> Mid -> Short)
        // with smooth C1 cascaded ghost checking against the running HDR estimate.
        let mut other_groups: Vec<usize> = (0..groups.len())
            .filter(|&i| i != ref_group_idx && !groups[i].frames.is_empty())
            .collect();
        other_groups.sort_by(|&a, &b| groups[b].exposure.total_cmp(&groups[a].exposure));
        let r_read_ref = 0.6 + 0.25 * ref_gain.max(1.0);
        let clip_rad_ref = (camera.clip - camera.black - 0.5 * CLIP_TAPER).max(1.0) / ref_exp;

        for g_idx in other_groups {
            let group = &groups[g_idx];
            let g_gain = estimate_group_gain(group.exposure, base, options.sensor_gain);
            let (g_mean, g_weight, g_clip) = merge_group(
                group,
                stride,
                camera,
                &reference,
                ref_clip_guide,
                g_gain,
                false,
                0,
            );
            let g_exp = group.exposure.max(1e-6);
            let g_clip_level = (camera.clip - camera.black) / g_exp;
            for cy in 0..cells_y {
                let c_row = cy * cells_x;
                let r0 = 2 * cy * width;
                let r1 = (2 * cy + 1) * width;
                for cx in 0..cells_x {
                    let w_cells = g_weight.data[c_row + cx];
                    let gcw = g_clip.data[c_row + cx];
                    // Raise the per-cell clipped fallback ceiling only where this
                    // shorter group itself clipped, so a moving flash that clipped
                    // only in the reference stays continuous at `ref_clip_level`
                    // instead of jumping by `ref_exp / shortest_exp`.
                    let t_gc = ((1.0 - gcw) / 0.50).clamp(0.0, 1.0);
                    let g_clip_amt = t_gc * t_gc * (3.0 - 2.0 * t_gc);
                    if g_clip_amt > 0.0 {
                        let prev = hdr_ceil[c_row + cx];
                        hdr_ceil[c_row + cx] = prev + (prev.max(g_clip_level) - prev) * g_clip_amt;
                    }
                    if w_cells <= 1e-5 {
                        continue;
                    }
                    let x0 = 2 * cx;
                    let x1 = x0 + 1;
                    let g00 = g_mean.data[r0 + x0];
                    let g10 = g_mean.data[r0 + x1];
                    let g01 = g_mean.data[r1 + x0];
                    let g11 = g_mean.data[r1 + x1];

                    // Smooth cascaded HDR ghost check against the accumulated
                    // longer-exposure radiance (C1 smoothstep over reference
                    // unclipped confidence so clip boundaries never contour).
                    let acc_w = hdr_w[c_row + cx];
                    let acc_c = hdr_cells[c_row + cx];
                    let acc_conf = hdr_conf[c_row + cx];
                    let mut w_ghost = if acc_w > 1e-5 && acc_c > 0.5 && acc_conf > 0.05 {
                        let a_num = 0.25
                            * (hdr_num.data[r0 + x0]
                                + hdr_num.data[r0 + x1]
                                + hdr_num.data[r1 + x0]
                                + hdr_num.data[r1 + x1]);
                        let rad_acc = a_num / acc_w;
                        let a_g = 0.25 * (g00 + g10 + g01 + g11);
                        let rad_g = a_g / g_exp;
                        if rad_acc * ref_exp > 16.0 && a_g > 16.0 {
                            let var_acc = (r_read_ref * r_read_ref * acc_c) / (acc_w * acc_w)
                                + (0.12 * ref_gain.max(1.0) * rad_acc.max(0.0)) / acc_w;
                            let sig_g = raw_sigma(a_g, g_gain) / (g_exp * w_cells.sqrt());
                            let sig_comb = (var_acc + sig_g * sig_g).sqrt();
                            let ratio = (rad_g - rad_acc).abs() / (4.5 * sig_comb).max(1e-7);
                            let r2 = ratio * ratio;
                            let raw_ghost = 1.0 / (1.0 + r2 * r2);
                            let t_c = ((acc_conf - 0.05) / 0.65).clamp(0.0, 1.0);
                            let conf = t_c * t_c * (3.0 - 2.0 * t_c);
                            1.0 - conf * (1.0 - raw_ghost)
                        } else {
                            1.0
                        }
                    } else {
                        1.0
                    };

                    // Lower-bound physical consistency at clipped reference cells:
                    // if the reference exposure clipped here, true radiance at t=0
                    // was >= clip_rad_ref. A shorter bracket whose brightest channel
                    // is much darker means the bright object moved/vanished (e.g. a
                    // video or headlight), so reject it instead of punching a dark
                    // hole inside the highlight.
                    if g_exp < ref_exp * 0.95 && acc_conf < 0.85 {
                        let peak_g = g00.max(g10).max(g01).max(g11);
                        let rad_peak_g = peak_g / g_exp;
                        let t_val = ((rad_peak_g - 0.68 * clip_rad_ref)
                            / (0.30 * clip_rad_ref).max(1e-7))
                        .clamp(0.0, 1.0);
                        let w_down = t_val * t_val * (3.0 - 2.0 * t_val);
                        let t_cl = ((0.85 - acc_conf) / 0.85).clamp(0.0, 1.0);
                        let clip_amt = t_cl * t_cl * (3.0 - 2.0 * t_cl);
                        w_ghost *= 1.0 - clip_amt * (1.0 - w_down);
                    }
                    let w_ghost = ((w_ghost - 0.05) / 0.95).max(0.0);

                    let eff_cells = w_cells * w_ghost;
                    let w_rad = eff_cells * g_exp;
                    hdr_w[c_row + cx] += w_rad;
                    hdr_cells[c_row + cx] += eff_cells;
                    hdr_conf[c_row + cx] = acc_conf.max(gcw * w_ghost);
                    hdr_num.data[r0 + x0] += g00 * eff_cells;
                    hdr_num.data[r0 + x1] += g10 * eff_cells;
                    hdr_num.data[r1 + x0] += g01 * eff_cells;
                    hdr_num.data[r1 + x1] += g11 * eff_cells;
                }
            }
        }

        // Finalize HDR linear radiance mosaic. Cells whose accepted confidence
        // drops toward 0 smoothly blend toward their per-cell clipped ceiling
        // (`hdr_ceil`) with zero step discontinuity across Bayer boundaries.
        for cy in 0..cells_y {
            let c_row = cy * cells_x;
            let r0 = 2 * cy * width;
            let r1 = (2 * cy + 1) * width;
            for cx in 0..cells_x {
                let w = hdr_w[c_row + cx];
                let ceil_rad = hdr_ceil[c_row + cx];
                let conf = hdr_conf[c_row + cx];
                let x0 = 2 * cx;
                let x1 = x0 + 1;
                let t_fb = ((0.25 - conf) / 0.25).clamp(0.0, 1.0);
                let fb_s = t_fb * t_fb * (3.0 - 2.0 * t_fb);
                let prior_w = 0.10 * ref_exp * fb_s;
                let denom = w + prior_w;
                if denom > 1e-6 {
                    let inv = 1.0 / denom;
                    let add = prior_w * ceil_rad;
                    hdr_num.data[r0 + x0] = (hdr_num.data[r0 + x0] + add) * inv;
                    hdr_num.data[r0 + x1] = (hdr_num.data[r0 + x1] + add) * inv;
                    hdr_num.data[r1 + x0] = (hdr_num.data[r1 + x0] + add) * inv;
                    hdr_num.data[r1 + x1] = (hdr_num.data[r1 + x1] + add) * inv;
                } else {
                    hdr_num.data[r0 + x0] = ceil_rad;
                    hdr_num.data[r0 + x1] = ceil_rad;
                    hdr_num.data[r1 + x0] = ceil_rad;
                    hdr_num.data[r1 + x1] = ceil_rad;
                }
                let t_cb = ((0.50 - conf) / 0.50).clamp(0.0, 1.0);
                short_clip[c_row + cx] = t_cb * t_cb * (3.0 - 2.0 * t_cb);
            }
        }

        // Effective photon-equivalent frame count relative to `base`.
        let eff_frames: f32 = groups
            .iter()
            .map(|g| g.frames.len() as f32 * (g.exposure / base.max(1.0)).clamp(0.1, 3.0))
            .sum();
        (hdr_num, short_clip, eff_frames.max(1.0), shortest.max(1e-6))
    };

    let mut noise = NoiseProfile::compute(
        options.sensor_gain,
        digital,
        effective_frames,
        rendering.processing.denoise,
        options.brighten_low_light,
    );
    if npu_prepass {
        noise = noise.for_npu_prepass();
    }

    // Stage 2: Bayer bad-pixel correction + 17x13 lens shading.
    let sigma_floor = 2.0 * options.sensor_gain.max(1.0) / base.max(1.0);
    bpc_and_shading(&mut mosaic, camera, rendering, sigma_floor);

    // Stage 3: Edge-directed Hamilton-Adams demosaicing.
    let mut rgb = demosaic_edge_directed(&mosaic, camera.bayer.cell());
    drop(mosaic);
    let merged = started.elapsed();

    // Stage 4: White balance + highlight color reconstruction + digital lift + denoise.
    let scale = base / (1023.0 - camera.black);
    let sat_rad = (camera.clip - camera.black) / shortest_exp.max(1e-6);
    let sat_rgb = [
        sat_rad * rendering.wb[0] * scale,
        sat_rad * rendering.wb[1] * scale,
        sat_rad * rendering.wb[2] * scale,
    ];
    apply_wb_and_lift(&mut rgb, rendering.wb, scale, digital, sat_rgb);
    denoise_rgb(&mut rgb, &noise);

    // Stage 5: Halo-free guided-filter local tone mapping.
    apply_local_tone_map(
        &mut rgb,
        options.dro,
        options.brighten_low_light,
        noise.eff_iso,
        multi_exposure,
    );

    // Stage 6: Colour matrix, smooth highlight clip rolloff, filmic tone LUT,
    // and rotation/mirror into upright RGB8.
    let m = rendering.ccm;
    let tone = Tone::new();
    let (out_width, out_height) = turned(width, height, camera.rotation);
    let mut pixels = vec![0u8; out_width * out_height * 3];
    for y in 0..height {
        let row = y * width;
        let cy_row = (y / 2) * cells_x;
        for x in 0..width {
            let at = row + x;
            let r = rgb[0].data[at];
            let g = rgb[1].data[at];
            let b = rgb[2].data[at];
            let mut colour = [
                m[0] * r + m[1] * g + m[2] * b,
                m[3] * r + m[4] * g + m[5] * b,
                m[6] * r + m[7] * g + m[8] * b,
            ];
            let clip_blend = shortest_clipped[cy_row + x / 2];
            if clip_blend > 0.0 {
                for ch in &mut colour {
                    *ch += (TONE_RANGE - *ch) * clip_blend;
                }
            }
            let (ox, oy) = place(x, y, width, height, camera.rotation, options.mirror);
            let pixel = (oy * out_width + ox) * 3;
            pixels[pixel..pixel + 3].copy_from_slice(&tone.display(colour));
        }
    }
    drop(rgb);

    // Stage 7: Noise-gated halo-free luminance sharpening.
    sharpen_srgb(&mut pixels, out_width, out_height, &noise);

    let (pixels, out_width, out_height) = crop(pixels, out_width, out_height, zoom);
    let (pixels, out_width, out_height) = match size {
        Some(size) => fit(pixels, out_width, out_height, size),
        None => (pixels, out_width, out_height),
    };
    Ok((pixels, out_width, out_height, merged))
}

/// Develops the burst into a JPEG written to `out`. `rendering` is the white
/// balance and matrix of the preview when the shutter was pressed, `base`
/// its exposure on the sensor (microseconds x analogue gain) and `digital`
/// its digital gain. With a `size`, the photo is the middle of the frame
/// at its aspect ratio, scaled to it.
#[allow(clippy::too_many_arguments)]
pub fn develop(
    groups: &[Group],
    camera: &Camera,
    stride: usize,
    base: f32,
    digital: f32,
    zoom: f32,
    size: Option<(u32, u32)>,
    rendering: &Rendering,
    out: File,
) -> std::io::Result<()> {
    develop_with_options(
        groups,
        camera,
        stride,
        base,
        digital,
        zoom,
        size,
        rendering,
        &DevelopOptions::default(),
        out,
    )
}

/// Develops the burst into a JPEG written to `out` with configurable quality,
/// selfie mirroring, dynamic range optimization, GPU acceleration, and EXIF
/// metadata injection.
#[allow(clippy::too_many_arguments)]
pub fn develop_with_options(
    groups: &[Group],
    camera: &Camera,
    stride: usize,
    base: f32,
    digital: f32,
    zoom: f32,
    size: Option<(u32, u32)>,
    rendering: &Rendering,
    options: &DevelopOptions,
    out: File,
) -> std::io::Result<()> {
    let total_frames: usize = groups.iter().map(|group| group.frames.len()).sum();
    if groups.is_empty() || total_frames == 0 {
        return Err(std::io::Error::other("no frames to develop"));
    }
    let started = std::time::Instant::now();
    let effective_frames: f32 = if groups.len() == 1 && groups[0].frames.len() == 1 {
        1.0
    } else {
        groups
            .iter()
            .map(|g| g.frames.len() as f32 * (g.exposure / base.max(1.0)).clamp(0.1, 3.0))
            .sum::<f32>()
            .max(1.0)
    };
    let want_npu = match options.npu_denoise {
        crate::proto::NpuDenoise::Off => false,
        crate::proto::NpuDenoise::On => true,
        crate::proto::NpuDenoise::LowLight => {
            options.brighten_low_light
                || options.sensor_gain >= 3.5
                || digital > 1.05
                || (options.sensor_gain.max(1.0) * digital.max(1.0)) / effective_frames.sqrt()
                    >= 3.0
        }
    };
    let use_npu = if want_npu {
        match crate::npu::prepare() {
            Ok(()) => true,
            Err(err) => {
                eprintln!(
                    "braun: {} NPU denoise unavailable ({err}); using classical ISP",
                    camera.name
                );
                false
            }
        }
    } else {
        false
    };

    let (mut pixels, out_width, out_height, merged, backend) = match &options.gpu {
        Some(gpu) => match crate::photo_gpu::develop_to_rgb_gpu_prepass(
            gpu, groups, camera, stride, base, digital, zoom, size, rendering, options, use_npu,
        ) {
            Ok((px, w, h, m)) => (px, w, h, m, "gpu"),
            Err(err) => {
                eprintln!(
                    "braun: {} GPU photo failed ({err}); falling back to CPU",
                    camera.name
                );
                let (px, w, h, m) = develop_to_rgb_cpu_prepass(
                    groups, camera, stride, base, digital, zoom, size, rendering, options, use_npu,
                )?;
                (px, w, h, m, "cpu")
            }
        },
        None => {
            let (px, w, h, m) = develop_to_rgb_cpu_prepass(
                groups, camera, stride, base, digital, zoom, size, rendering, options, use_npu,
            )?;
            (px, w, h, m, "cpu")
        }
    };

    let mut npu_elapsed: Option<std::time::Duration> = None;
    if use_npu {
        let base_noise = NoiseProfile::compute(
            options.sensor_gain,
            digital,
            effective_frames,
            rendering.processing.denoise,
            options.brighten_low_light,
        );
        match crate::npu::denoise_rgb8(&mut pixels, out_width, out_height) {
            Ok(dt) => {
                let post = base_noise.for_npu_post_sharpen();
                sharpen_srgb(&mut pixels, out_width, out_height, &post);
                npu_elapsed = Some(dt);
            }
            Err(err) => {
                eprintln!(
                    "braun: {} NPU denoise failed ({err}); keeping ISP output",
                    camera.name
                );
                sharpen_srgb(&mut pixels, out_width, out_height, &base_noise);
            }
        }
    }

    let quality = options.quality.clamp(50, 100);
    let mut encoded = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut encoded, quality)
        .encode(
            &pixels,
            out_width as u32,
            out_height as u32,
            image::ExtendedColorType::Rgb8,
        )
        .map_err(std::io::Error::other)?;
    let final_bytes = match &options.exif {
        Some(meta) => {
            let mut meta = meta.clone();
            meta.width = out_width as u32;
            meta.height = out_height as u32;
            crate::exif::inject_exif(&encoded, &meta)
        }
        None => encoded,
    };
    let mut file = std::io::BufWriter::new(out);
    file.write_all(&final_bytes)?;
    file.flush()?;
    if let Some(npu_dt) = npu_elapsed {
        eprintln!(
            "braun: {} photo ({out_width}x{out_height}, {backend}+npu) from {total_frames} frames: isp {:.2} s, npu {:.2} s, done {:.2} s",
            camera.name,
            merged.as_secs_f32(),
            npu_dt.as_secs_f32(),
            started.elapsed().as_secs_f32()
        );
    } else {
        eprintln!(
            "braun: {} photo ({out_width}x{out_height}, {backend}) from {total_frames} frames: isp {:.2} s, done {:.2} s",
            camera.name,
            merged.as_secs_f32(),
            started.elapsed().as_secs_f32()
        );
    }
    Ok(())
}

/// The middle `1 / zoom` of an RGB image, as the preview showed it.
pub(crate) fn crop(
    image: Vec<u8>,
    width: usize,
    height: usize,
    zoom: f32,
) -> (Vec<u8>, usize, usize) {
    let (seen_x, seen_y) = isp::cropped(width, height, zoom);
    (middle(image, width, height, seen_x, seen_y), seen_x, seen_y)
}

/// The middle `seen_x` x `seen_y` of an RGB `image`.
fn middle(image: Vec<u8>, width: usize, height: usize, seen_x: usize, seen_y: usize) -> Vec<u8> {
    if (seen_x, seen_y) == (width, height) {
        return image;
    }
    let (first_x, first_y) = ((width - seen_x) / 2, (height - seen_y) / 2);
    let mut out = Vec::with_capacity(seen_x * seen_y * 3);
    for y in first_y..first_y + seen_y {
        out.extend_from_slice(&image[(y * width + first_x) * 3..][..seen_x * 3]);
    }
    out
}

/// The middle of an RGB `image` at the aspect ratio of `size`, scaled to it.
pub(crate) fn fit(
    image: Vec<u8>,
    width: usize,
    height: usize,
    size: (u32, u32),
) -> (Vec<u8>, usize, usize) {
    let (out_width, out_height) = (size.0 as usize, size.1 as usize);
    let (seen_x, seen_y) = if width * out_height > height * out_width {
        (height * out_width / out_height, height)
    } else {
        (width, width * out_height / out_width)
    };
    let image = middle(image, width, height, seen_x, seen_y);
    if (seen_x, seen_y) == (out_width, out_height) {
        return (image, out_width, out_height);
    }
    let seen = image::RgbImage::from_raw(seen_x as u32, seen_y as u32, image)
        .expect("the middle is seen_x x seen_y RGB");
    let scaled =
        image::imageops::resize(&seen, size.0, size.1, image::imageops::FilterType::Triangle);
    (scaled.into_raw(), out_width, out_height)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::{Bayer, Camera, Colour, Facing, Pipeline};

    /// An RGB image whose red is the column and green the row.
    fn ramp(width: usize, height: usize) -> Vec<u8> {
        (0..height)
            .flat_map(|y| (0..width).flat_map(move |x| [x as u8, y as u8, 0]))
            .collect()
    }

    /// A plane of `width` x `height` cells from `value(x, y)`.
    fn plane(width: usize, height: usize, value: impl Fn(usize, usize) -> f32) -> Plane {
        let mut plane = Plane::new(width, height);
        for y in 0..height {
            for x in 0..width {
                plane.data[y * width + x] = value(x, y);
            }
        }
        plane
    }

    /// Repeatable noise in 0..1.
    fn noise(seed: u64, x: usize, y: usize) -> f32 {
        let mut h = 0;
        for value in [seed, x as u64, y as u64] {
            h = (h ^ value).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            h ^= h >> 29;
            h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
            h ^= h >> 32;
        }
        (h >> 40) as f32 / (1u64 << 24) as f32
    }

    /// Detail at every scale and repeating at none, as a scene has: noise
    /// smoothed over 64, 16 and 4 cells.
    fn scene(x: usize, y: usize) -> f32 {
        [(64usize, 1.0), (16, 0.5), (4, 0.25)]
            .iter()
            .map(|&(size, weight)| {
                let (cx, cy) = (x / size, y / size);
                let (fx, fy) = (
                    (x % size) as f32 / size as f32,
                    (y % size) as f32 / size as f32,
                );
                let at = |dx, dy| noise(size as u64, cx + dx, cy + dy);
                let top = at(0, 0) * (1.0 - fx) + at(1, 0) * fx;
                let bottom = at(0, 1) * (1.0 - fx) + at(1, 1) * fx;
                weight * (top * (1.0 - fy) + bottom * fy)
            })
            .sum()
    }

    fn test_camera(width: u32, height: u32, bayer: Bayer, rotation: u32) -> Camera {
        Camera {
            id: "test".into(),
            model: "test".into(),
            name: "TEST".into(),
            entity: "test".into(),
            media: std::path::PathBuf::new(),
            phy: "phy0".into(),
            pipeline: Pipeline::QcomCamss,
            facing: Facing::Front,
            role: None,
            zoom: None,
            width,
            height,
            bayer,
            black: 64.0,
            clip: 1000.0,
            line_us: 10.0,
            min_lines: 4,
            max_lines: 1000,
            line_step: 1,
            gain: None,
            gain_codes: 0..=0,
            max_gain: 16.0,
            rotation,
            mirror: true,
            lens: None,
            ois: None,
            colour: Colour::untuned(),
            tuned: false,
            notes: Vec::new(),
        }
    }

    fn pack_raw10(width: usize, height: usize, sample_at: impl Fn(usize, usize) -> u16) -> Vec<u8> {
        let stride = width * 5 / 4;
        let mut frame = vec![0u8; stride * height];
        for y in 0..height {
            let row = &mut frame[y * stride..][..stride];
            for group in 0..width / 4 {
                let mut lsb = 0u8;
                for sub in 0..4 {
                    let v = sample_at(group * 4 + sub, y).min(1023);
                    row[group * 5 + sub] = (v >> 2) as u8;
                    lsb |= ((v & 3) as u8) << (sub * 2);
                }
                row[group * 5 + 4] = lsb;
            }
        }
        frame
    }

    const W: usize = 640;
    const H: usize = 480;

    #[test]
    fn align_finds_a_shift_through_a_different_exposure() {
        let reference = plane(W, H, |x, y| scene(x + 20, y + 20) + 0.05 * noise(1, x, y));
        let frame = plane(W, H, |x, y| {
            0.5 * scene(x + 13, y + 25) + 2.0 + 0.05 * noise(2, x, y)
        });
        assert_eq!(align(&pyramid(reference, 5), &pyramid(frame, 5)), (7, -5));
    }

    #[test]
    fn align_keeps_noise_where_it_is() {
        for seed in 0..8 {
            let reference = plane(W, H, |x, y| noise(seed, x, y));
            let frame = plane(W, H, |x, y| noise(seed + 100, x, y));
            assert_eq!(align(&pyramid(reference, 5), &pyramid(frame, 5)), (0, 0));
        }
    }

    #[test]
    fn lucky_reference_picks_sharpest_frame() {
        let sharp = plane(
            128,
            96,
            |x, y| if (x / 4 + y / 4) % 2 == 0 { 1.0 } else { 0.0 },
        );
        let mut blurry = Plane::new(128, 96);
        for y in 0..96 {
            for x in 0..128 {
                let mut s = 0.0;
                for dy in -2isize..=2 {
                    for dx in -2isize..=2 {
                        let sx = (x as isize + dx).clamp(0, 127) as usize;
                        let sy = (y as isize + dy).clamp(0, 95) as usize;
                        s += sharp.at(sx, sy);
                    }
                }
                blurry.data[y * 128 + x] = s / 25.0;
            }
        }
        assert_eq!(sharpest_index(&[blurry.clone(), sharp, blurry]), 1);
    }

    #[test]
    fn tile_align_tracks_local_motion() {
        // Right half shifted by (+3, -2) cells relative to left half.
        let reference = plane(128, 96, |x, y| scene(x + 20, y + 20));
        let frame = plane(128, 96, |x, y| {
            if x >= 64 {
                scene(x + 17, y + 22)
            } else {
                scene(x + 20, y + 20)
            }
        });
        let field = align_tiles(&pyramid(reference, 4), &pyramid(frame, 4), (0, 0), 100.0);
        let left = field.at_cell(16, 48);
        let right = field.at_cell(96, 48);
        assert!(left.0.abs() < 0.25 && left.1.abs() < 0.25, "left={left:?}");
        assert!(
            (right.0 - 3.0).abs() < 0.25 && (right.1 + 2.0).abs() < 0.25,
            "right={right:?}"
        );
    }

    #[test]
    fn robust_merge_averages_noise_and_rejects_moving_ghost() {
        let (w, h) = (96usize, 64usize);
        let stride = w * 5 / 4;
        let camera = test_camera(w as u32, h as u32, Bayer::Rggb, 0);
        // 6 frames of a static grey background with Gaussian-like noise, plus a
        // bright moving bar that jumps across the frame in frames 1..5.
        let frames: Vec<Vec<u8>> = (0..6)
            .map(|f| {
                pack_raw10(w, h, |x, y| {
                    let n = (noise(f as u64 + 10, x, y) - 0.5) * 24.0;
                    let mut val = 300.0 + n;
                    if f > 0 && (40..56).contains(&x) && (20..44).contains(&y) {
                        val = 820.0; // Moving ghost absent from reference frame 0.
                    }
                    val.round().clamp(0.0, 1023.0) as u16
                })
            })
            .collect();
        let group = Group {
            exposure: 10_000.0,
            frames,
        };
        let ref_g = guide(
            &green_and_peak(&group.frames[0], stride, &camera).0,
            group.exposure,
        );
        let ref_pyr = pyramid(ref_g, 4);
        let (merged, _, _) = merge_group(&group, stride, &camera, &ref_pyr, 100.0, 1.0, true, 0);

        let m = &merged;
        // Inside the moving-object zone, the ghost must be rejected (~236 ADU above black).
        let ghost_mean: f32 = (22..42)
            .flat_map(|y| (42..54).map(move |x| m.at(x, y)))
            .sum::<f32>()
            / (20 * 12) as f32;
        assert!(
            (ghost_mean - 236.0).abs() < 20.0,
            "ghost leaked into merged frame: mean={ghost_mean}"
        );

        // Static region variance must drop markedly compared to a single frame.
        let static_vals: Vec<f32> = (8..56)
            .flat_map(|y| (4..32).map(move |x| m.at(x, y)))
            .collect();
        let mean = static_vals.iter().sum::<f32>() / static_vals.len() as f32;
        let std = (static_vals.iter().map(|v| (v - mean).powi(2)).sum::<f32>()
            / static_vals.len() as f32)
            .sqrt();
        // Single-frame uniform [-12, 12] has std ~6.9; 6-frame merge should be < 3.6.
        assert!(std < 3.8, "noise did not average down: std={std}");
    }

    #[test]
    fn bpc_removes_isolated_hot_and_dead_pixels() {
        let camera = test_camera(32, 32, Bayer::Rggb, 0);
        let rendering = Rendering::neutral(&camera.colour);
        let mut mosaic = plane(32, 32, |_, _| 0.5);
        mosaic.data[16 * 32 + 16] = 5.0; // Hot pixel
        mosaic.data[10 * 32 + 10] = 0.0; // Dead pixel
        bpc_and_shading(&mut mosaic, &camera, &rendering, 0.005);
        assert!((mosaic.at(16, 16) - 0.5).abs() < 1e-4);
        assert!((mosaic.at(10, 10) - 0.5).abs() < 1e-4);
    }

    #[test]
    fn edge_directed_demosaic_reconstructs_sharp_vertical_edge_without_false_colour() {
        // Pure neutral vertical step edge: left = 0.2, right = 0.8 (R=G=B everywhere).
        let mosaic = plane(32, 32, |x, _| if x < 16 { 0.2 } else { 0.8 });
        let rgb = demosaic_edge_directed(&mosaic, Bayer::Rggb.cell());
        let mut max_chroma_err = 0.0f32;
        for y in 4..28 {
            for x in 4..28 {
                let r = rgb[0].at(x, y);
                let g = rgb[1].at(x, y);
                let b = rgb[2].at(x, y);
                let err = (r - g).abs().max((b - g).abs());
                max_chroma_err = max_chroma_err.max(err);
            }
        }
        assert!(
            max_chroma_err < 0.05,
            "false colour at sharp vertical edge: max_chroma_err={max_chroma_err}"
        );
    }

    #[test]
    fn chroma_denoise_cleans_colour_noise_and_preserves_colour_edge() {
        let (w, h) = (48usize, 48usize);
        let mut rgb = [Plane::new(w, h), Plane::new(w, h), Plane::new(w, h)];
        for y in 0..h {
            for x in 0..w {
                let nr = (noise(1, x, y) - 0.5) * 0.16;
                let nb = (noise(2, x, y) - 0.5) * 0.16;
                let idx = y * w + x;
                if x < w / 2 {
                    // Noisy neutral grey left half
                    rgb[0].data[idx] = (0.35 + nr).max(0.01);
                    rgb[1].data[idx] = 0.35;
                    rgb[2].data[idx] = (0.35 + nb).max(0.01);
                } else {
                    // Clean saturated red right half
                    rgb[0].data[idx] = 0.70;
                    rgb[1].data[idx] = 0.15;
                    rgb[2].data[idx] = 0.15;
                }
            }
        }
        let chroma_var = |planes: &Rgb| -> f32 {
            let mut sum = 0.0;
            let mut n = 0;
            for y in 6..h - 6 {
                for x in 6..w / 2 - 4 {
                    let c = planes[0].at(x, y) - planes[2].at(x, y);
                    sum += c * c;
                    n += 1;
                }
            }
            (sum / n as f32).sqrt()
        };
        let before = chroma_var(&rgb);
        let noise_prof = NoiseProfile::compute(8.0, 1.0, 1.0, true, false);
        denoise_rgb(&mut rgb, &noise_prof);
        let after = chroma_var(&rgb);
        assert!(
            after < before * 0.55,
            "chroma noise not suppressed: before={before} after={after}"
        );
        // Right half must remain strongly red right up near the boundary.
        let r_edge = rgb[0].at(w / 2 + 2, h / 2);
        let g_edge = rgb[1].at(w / 2 + 2, h / 2);
        assert!(
            r_edge > g_edge * 3.0,
            "colour edge bled: r={r_edge} g={g_edge}"
        );
    }

    #[test]
    fn guided_ltm_lifts_shadows_and_compresses_hdr_highlights() {
        let (w, h) = (96usize, 96usize);
        let mut rgb = [Plane::new(w, h), Plane::new(w, h), Plane::new(w, h)];
        for y in 0..h {
            for x in 0..w {
                let v = if x < w / 2 { 0.015 } else { 2.4 };
                let i = y * w + x;
                rgb[0].data[i] = v;
                rgb[1].data[i] = v;
                rgb[2].data[i] = v;
            }
        }
        apply_local_tone_map(&mut rgb, false, false, 0.5, true);
        let shadow = rgb[1].at(16, 48);
        let hi = rgb[1].at(80, 48);
        assert!(shadow > 0.020, "shadows were not lifted: {shadow}");
        assert!(hi < 2.1, "HDR highlights were not compressed: {hi}");

        // With low-light brightening enabled on the same dark+HDR scene,
        // shadows brighten further and highlights pull down more strongly.
        let mut bright_rgb = [Plane::new(w, h), Plane::new(w, h), Plane::new(w, h)];
        for y in 0..h {
            for x in 0..w {
                let v = if x < w / 2 { 0.015 } else { 2.4 };
                let i = y * w + x;
                bright_rgb[0].data[i] = v;
                bright_rgb[1].data[i] = v;
                bright_rgb[2].data[i] = v;
            }
        }
        apply_local_tone_map(&mut bright_rgb, false, true, 16.0, true);
        let bright_shadow = bright_rgb[1].at(16, 48);
        let bright_hi = bright_rgb[1].at(80, 48);
        assert!(
            bright_shadow > shadow * 1.25,
            "brightened LTM should lift dark shadows more: normal={shadow} bright={bright_shadow}"
        );
        assert!(
            bright_hi < hi * 0.85,
            "brightened LTM should compress HDR highlights more: normal={hi} bright={bright_hi}"
        );
    }

    #[test]
    fn fit_takes_the_middle_at_the_aspect_ratio() {
        let (pixels, width, height) = fit(ramp(30, 40), 30, 40, (30, 22));
        assert_eq!((width, height), (30, 22));
        assert_eq!(pixels.len(), 30 * 22 * 3);
        assert_eq!(&pixels[..3], &[0, 9, 0]);
        let image = ramp(40, 30);
        assert_eq!(fit(image.clone(), 40, 30, (40, 30)), (image, 40, 30));
        let (pixels, width, height) = fit(ramp(40, 30), 40, 30, (20, 15));
        assert_eq!((width, height, pixels.len()), (20, 15, 20 * 15 * 3));
    }

    #[test]
    fn dro_lifts_shadows_and_compresses_highlights_monotonically() {
        assert!(dro_scale(0.02) > 1.4);
        assert!(dro_scale(1.5) < 0.85);
        let mut prev = 0.0f32;
        for step in 0..=400 {
            let lum = step as f32 * 0.01;
            let mapped = lum * dro_scale(lum);
            assert!(mapped >= prev, "non-monotonic at {lum}: {mapped} < {prev}");
            prev = mapped;
        }
    }

    #[test]
    fn single_frame_develop_supports_mirror_dro_and_exif() {
        use crate::exif::ExifMetadata;

        let width = 16usize;
        let height = 16usize;
        let stride = width * 5 / 4;
        let frame = pack_raw10(width, height, |x, _| if x < width / 2 { 120 } else { 400 });
        let camera = test_camera(width as u32, height as u32, Bayer::Rggb, 0);
        let rendering = Rendering::neutral(&camera.colour);
        let groups = vec![Group {
            exposure: 10_000.0,
            frames: vec![frame],
        }];
        let meta = ExifMetadata {
            make: "Denial OS".into(),
            model: "TEST".into(),
            software: "Denial Camera (braun)".into(),
            timestamp_secs: Some(1_760_000_000),
            exposure_us: 10_000.0,
            iso: 100,
            ev_bias: 0.0,
            wb_auto: true,
            wb_kelvin: Some(5500),
            digital_zoom: 1.0,
            flash_fired: false,
            width: 16,
            height: 16,
            gps: None,
        };

        let render_to_bytes = |options: &DevelopOptions| -> Vec<u8> {
            let path = std::env::temp_dir().join(format!(
                "braun_photo_test_{}_{}_{}.jpg",
                std::process::id(),
                options.mirror as u8,
                options.dro as u8
            ));
            let file = File::create(&path).unwrap();
            develop_with_options(
                &groups, &camera, stride, 10_000.0, 1.0, 1.0, None, &rendering, options, file,
            )
            .unwrap();
            let bytes = std::fs::read(&path).unwrap();
            let _ = std::fs::remove_file(&path);
            bytes
        };

        let normal = render_to_bytes(&DevelopOptions {
            quality: 92,
            mirror: false,
            dro: false,
            exif: Some(meta.clone()),
            ..Default::default()
        });
        assert_eq!(&normal[..4], &[0xFF, 0xD8, 0xFF, 0xE1]);

        let mirrored = render_to_bytes(&DevelopOptions {
            quality: 92,
            mirror: true,
            dro: false,
            exif: Some(meta.clone()),
            ..Default::default()
        });
        let img_normal = image::load_from_memory(&normal).unwrap().to_rgb8();
        let img_mirrored = image::load_from_memory(&mirrored).unwrap().to_rgb8();
        assert!(img_normal.get_pixel(2, 8)[1] < img_normal.get_pixel(13, 8)[1]);
        assert!(img_mirrored.get_pixel(2, 8)[1] > img_mirrored.get_pixel(13, 8)[1]);

        let dro_bytes = render_to_bytes(&DevelopOptions {
            quality: 92,
            mirror: false,
            dro: true,
            exif: None,
            ..Default::default()
        });
        let img_dro = image::load_from_memory(&dro_bytes).unwrap().to_rgb8();
        assert!(img_dro.get_pixel(2, 8)[1] > img_normal.get_pixel(2, 8)[1]);
    }

    #[test]
    fn tile_align_locks_clipped_reference_tiles_to_global_shift() {
        // Reproduces a backlit window: reference is saturated white (>= clip_guide)
        // across the right half, while a shorter bracket still has high-contrast
        // mesh texture there. Clipped reference tiles must stay at global (0, 0).
        let clip_guide = 6.5f32;
        let reference = plane(128, 96, |x, y| {
            if x >= 64 {
                clip_guide + 0.1
            } else {
                scene(x + 20, y + 20)
            }
        });
        let short_frame = plane(128, 96, |x, y| {
            if x >= 64 {
                // High-contrast window mesh shifted relative to nothing in clipped ref.
                2.0 + if (x + y) % 7 < 2 { 1.5 } else { 0.0 }
            } else {
                scene(x + 20, y + 20)
            }
        });
        let field = align_tiles(
            &pyramid(reference, 4),
            &pyramid(short_frame, 4),
            (0, 0),
            clip_guide,
        );
        for cy in (8..88).step_by(16) {
            for cx in (72..120).step_by(16) {
                let s = field.at_cell(cx, cy);
                assert!(
                    s.0.abs() < 0.01 && s.1.abs() < 0.01,
                    "clipped tile at ({cx},{cy}) drifted from global shift: {s:?}"
                );
            }
        }
    }

    #[test]
    fn highlight_reconstruction_removes_green_clip_magenta_and_preserves_colours() {
        let sat = [2.0, 1.0, 1.6];
        // Neutral bright white where green clipped at 1.0 while R & B reached 1.45/1.40.
        let white = reconstruct_highlights(1.45, 1.0, 1.40, sat);
        assert!(
            white[1] > 1.38,
            "clipped green on neutral highlight must lift to match R/B: {white:?}"
        );
        // Vivid saturated blue where blue clipped at 1.6 while R/G are dark.
        let blue = reconstruct_highlights(0.10, 0.25, 1.60, sat);
        assert!(
            blue[2] > 1.55 && blue[0] < 0.15 && blue[1] < 0.30,
            "saturated blue highlight must stay blue: {blue:?}"
        );
    }

    #[test]
    fn bpc_preserves_thin_dark_lines_while_fixing_isolated_dead_pixel() {
        let (w, h) = (32usize, 32usize);
        let mut mosaic = Plane::new(w, h);
        // Bright background (0.8) with a 2-pixel-wide vertical dark mesh wire at x=16..18
        // and one truly isolated dead pixel at (6, 6).
        for y in 0..h {
            for x in 0..w {
                mosaic.data[y * w + x] = if x == 16 || x == 17 { 0.08 } else { 0.80 };
            }
        }
        mosaic.data[6 * w + 6] = 0.0;
        let camera = test_camera(w as u32, h as u32, Bayer::Rggb, 0);
        let rendering = Rendering::neutral(&camera.colour);
        bpc_and_shading(&mut mosaic, &camera, &rendering, 0.005);
        // Isolated dead pixel is repaired.
        assert!(
            mosaic.at(6, 6) > 0.70,
            "isolated dead pixel not repaired: {}",
            mosaic.at(6, 6)
        );
        // Thin dark wire stays dark (no false dead-pixel clamping -> no green fringe).
        assert!(
            mosaic.at(16, 16) < 0.15 && mosaic.at(17, 16) < 0.15,
            "thin dark wire falsely clamped by BPC: ({}, {})",
            mosaic.at(16, 16),
            mosaic.at(17, 16)
        );
    }

    #[test]
    fn clipped_anchor_rejects_dark_moving_ghost_without_hole() {
        // Reproduces a bright transient flash clipped in the reference anchor
        // while subsequent same-exposure frames and a 16x shorter HDR bracket
        // see a dark background there. Neither intra-group accumulation nor
        // inter-group HDR merge may punch a dark hole or neon contour inside
        // the flash, while a static bright highlight must still recover.
        let (w, h) = (96usize, 96usize);
        let stride = w * 5 / 4;
        // Static textured neutral-grey background (raw values scaled by 1/wb
        // so white-balanced background is grey, matching a real sensor) so
        // global/tile alignment locks cleanly.
        let wb = [2.2f32, 1.0, 1.3];
        let bg_raw = |x: usize, y: usize, amp: f32| -> u16 {
            let pat = ((x / 4 + y / 4) % 2) as f32 * amp;
            let lum = 180.0 + pat;
            // BGGR Bayer: (0,0)=B, (1,0)=G, (0,1)=G, (1,1)=R
            let inv_wb = match (x & 1, y & 1) {
                (1, 1) => 1.0 / wb[0],
                (0, 0) => 1.0 / wb[2],
                _ => 1.0 / wb[1],
            };
            (64.0 + lum * inv_wb).round().clamp(64.0, 1023.0) as u16
        };
        // Anchor frame: crisp checkerboard + clipped moving flash in left-center
        // (x 16..40, y 32..64) + static super-bright patch in right-center (x 56..80).
        let f_anchor = pack_raw10(w, h, |x, y| {
            if (32..64).contains(&y) && ((16..40).contains(&x) || (56..80).contains(&x)) {
                1023
            } else {
                bg_raw(x, y, 80.0)
            }
        });
        // Non-anchor same-exposure frames: slightly softer background so `f_anchor`
        // wins lucky-reference selection; moving flash vanished (dark there),
        // static highlight remains clipped.
        let f_later = pack_raw10(w, h, |x, y| {
            if (32..64).contains(&y) && (56..80).contains(&x) {
                1023
            } else {
                bg_raw(x, y, 50.0)
            }
        });
        // 16x shorter bracket: moving flash vanished (dark), static highlight
        // is unclipped at neutral 420 ADU green (~6x reference clip).
        let f_short = pack_raw10(w, h, |x, y| {
            if (32..64).contains(&y) && (56..80).contains(&x) {
                let inv_wb = match (x & 1, y & 1) {
                    (1, 1) => 1.0 / wb[0],
                    (0, 0) => 1.0 / wb[2],
                    _ => 1.0 / wb[1],
                };
                (64.0 + 360.0 * inv_wb).round() as u16
            } else {
                64 + ((bg_raw(x, y, 80.0) - 64) / 16)
            }
        });
        let groups = vec![
            Group {
                exposure: 160_000.0,
                frames: vec![f_anchor, f_later.clone(), f_later],
            },
            Group {
                exposure: 10_000.0,
                frames: vec![f_short.clone(), f_short],
            },
        ];
        let camera = test_camera(w as u32, h as u32, Bayer::Bggr, 0);
        let mut rendering = Rendering::neutral(&camera.colour);
        rendering.wb = wb;
        let opts = DevelopOptions {
            sensor_gain: 8.0,
            dro: true,
            ..DevelopOptions::default()
        };
        let (rgb, rw, rh, _) = develop_to_rgb_cpu(
            &groups, &camera, stride, 160_000.0, 1.0, 1.0, None, &rendering, &opts,
        )
        .unwrap();
        assert_eq!((rw, rh), (w, h));
        // Interior of moving flash (28, 48) must stay clean bright neutral white
        // (no dark hole from later frames or short bracket, no pink WB cast).
        let p_flash = (48 * w + 28) * 3;
        let flash_rgb = [rgb[p_flash], rgb[p_flash + 1], rgb[p_flash + 2]];
        assert!(
            flash_rgb[0] > 235 && flash_rgb[1] > 235 && flash_rgb[2] > 235,
            "moving clipped flash got dark hole or colour cast: {flash_rgb:?}"
        );
        // Border of moving flash (x 14..20, y 48) must have no strong chroma spike.
        for x in 14..=20 {
            let p = (48 * w + x) * 3;
            let spread =
                rgb[p].max(rgb[p + 1]).max(rgb[p + 2]) - rgb[p].min(rgb[p + 1]).min(rgb[p + 2]);
            assert!(
                spread < 32,
                "moving flash boundary at x={x} has colour contour: {:?}",
                &rgb[p..p + 3]
            );
        }
        // Static bright highlight (68, 48) stays bright and clean.
        let p_static = (48 * w + 68) * 3;
        assert!(
            rgb[p_static] > 210 && rgb[p_static + 1] > 210 && rgb[p_static + 2] > 210,
            "static HDR highlight degraded: {:?}",
            &rgb[p_static..p_static + 3]
        );
    }

    /// Frames of one exposure as a shaking hand takes them: `value(x, y)` is
    /// the scene's light per cell over black, and each frame looks at it from
    /// its own place `at`, in cells. The first one is the sharpest.
    fn handheld(
        (w, h): (usize, usize),
        exposure: f32,
        at: &[(i32, i32)],
        value: impl Fn(i32, i32) -> f32,
    ) -> Group {
        let frames = at
            .iter()
            .enumerate()
            .map(|(idx, &(dx, dy))| {
                let crisp = if idx == 0 { 0.11 } else { 0.10 };
                pack_raw10(w, h, |x, y| {
                    let (x, y) = ((x / 2) as i32 + dx, (y / 2) as i32 + dy);
                    let grain = noise(1, (x + 64) as usize, (y + 64) as usize) - 0.5;
                    let light = value(x, y) * (1.0 + crisp * grain);
                    (64.0 + light * exposure).round().min(1023.0) as u16
                })
            })
            .collect();
        Group { exposure, frames }
    }

    /// The photo from the CPU and, where there is one, from the GPU, which
    /// must agree along the edges.
    fn develop_everywhere(
        (w, h): (usize, usize),
        groups: &[Group],
    ) -> Vec<(&'static str, Vec<u8>)> {
        let camera = test_camera(w as u32, h as u32, Bayer::Rggb, 0);
        let rendering = Rendering::neutral(&camera.colour);
        let opts = DevelopOptions::default();
        let stride = w * 5 / 4;
        let (cpu, _, _, _) = develop_to_rgb_cpu(
            groups, &camera, stride, 0.6, 1.0, 1.0, None, &rendering, &opts,
        )
        .unwrap();
        let Ok(gpu) = Gpu::new() else {
            eprintln!("skipping the GPU photo: no hardware Vulkan device");
            return vec![("cpu", cpu)];
        };
        let (gpu, _, _, _) = crate::photo_gpu::develop_to_rgb_gpu(
            &gpu, groups, &camera, stride, 0.6, 1.0, 1.0, None, &rendering, &opts,
        )
        .unwrap();
        let edge: Vec<f32> = (0..cpu.len())
            .filter(|i| {
                let (x, y) = (i / 3 % w, i / 3 / w);
                x.min(w - 1 - x).min(y).min(h - 1 - y) < 8
            })
            .map(|i| cpu[i].abs_diff(gpu[i]) as f32)
            .collect();
        let mad = edge.iter().sum::<f32>() / edge.len() as f32;
        assert!(mad < 1.0, "GPU vs CPU mismatch at the edges: MAD={mad:.3}");
        vec![("cpu", cpu), ("gpu", gpu)]
    }

    #[test]
    fn shaken_burst_keeps_dark_edges_dark() {
        // Nothing here comes near clipping. Every frame but the reference
        // moved the same way, so at two edges most frames have no data.
        let size = (512usize, 448usize);
        let light = |x: i32, y: i32| 40.0 + 100.0 * scene((x + 300) as usize, (y + 300) as usize);
        let burst = |at: &[(i32, i32)]| {
            [
                handheld(size, 1.0, at, light),
                handheld(size, 0.25, &at[1..4], light),
            ]
        };
        let steady = develop_everywhere(size, &burst(&[(0, 0); 5]));
        for way in [1, -1] {
            let moved = [(0, 0), (4, 4), (4, 4), (4, 0), (0, 4)].map(|(x, y)| (x * way, y * way));
            for ((path, shaken), (_, steady)) in
                develop_everywhere(size, &burst(&moved)).iter().zip(&steady)
            {
                let brighter = |i: usize| shaken[i] as i32 - steady[i] as i32;
                let worst = (0..shaken.len()).max_by_key(|&i| brighter(i)).unwrap();
                assert!(
                    brighter(worst) < 16,
                    "{path}, moved {way}: ({}, {}) is {} and {} without shake",
                    worst / 3 % size.0,
                    worst / 3 / size.0,
                    shaken[worst],
                    steady[worst]
                );
            }
        }
    }

    #[test]
    fn shaken_burst_keeps_highlights_at_the_edge() {
        // A window that only the short exposure holds reaches over the top
        // and the bottom of the frame, a lamp that clips in every frame over
        // its sides.
        let size = (512usize, 448usize);
        let light = |x: i32, y: i32| {
            let detail = scene((x + 300) as usize, (y + 300) as usize);
            if (100..140).contains(&x) && !(40..184).contains(&y) {
                1100.0 + 100.0 * detail
            } else if (90..130).contains(&y) && !(30..226).contains(&x) {
                9000.0
            } else {
                40.0 + 100.0 * detail
            }
        };
        for way in [1, -1] {
            let moved = [(0, 0), (4, 4), (4, 4), (4, 0)].map(|(x, y)| (x * way, y * way));
            let groups = [
                handheld(size, 1.0, &moved, light),
                // The sharpest frame lacks an edge that the other one has.
                handheld(size, 0.25, &[moved[1], moved[0]], light),
            ];
            for (path, photo) in develop_everywhere(size, &groups) {
                let at = |x: usize, y: usize| photo[(y * size.0 + x) * 3 + 1];
                for y in 200..240 {
                    for x in (0..16).chain(496..512) {
                        assert!(
                            at(x, y) >= 250,
                            "{path}, moved {way}: the lamp is {} at ({x}, {y})",
                            at(x, y)
                        );
                    }
                }
                for y in (0..16).chain(432..448) {
                    for x in 216..264 {
                        assert!(
                            (190..235).contains(&at(x, y)),
                            "{path}, moved {way}: the window is {} at ({x}, {y})",
                            at(x, y)
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn warp_marks_cells_outside_the_sensor() {
        let (w, h) = (64usize, 64usize);
        let stride = w * 5 / 4;
        let cam = test_camera(w as u32, h as u32, Bayer::Bggr, 0);
        let raw = pack_raw10(w, h, |_, _| 220);
        // Shifted by +4 cells in X and -3 cells in Y: right 4 cell columns and
        // top 3 cell rows fall outside the source sensor and hold no data.
        let tiles = TileField::uniform(w / 2, h / 2, (4, -3));
        let (_, cw) = unpack_aligned(&raw, stride, &cam, &tiles);
        assert_eq!(cw.at(0, 0), NO_DATA, "top shifted edge has no data");
        assert_eq!(
            cw.at(w / 2 - 1, 16),
            NO_DATA,
            "right shifted edge has no data"
        );
        assert!(
            cw.at(10, 10) > 0.99,
            "in-bounds interior cell should keep full weight"
        );
    }
}
