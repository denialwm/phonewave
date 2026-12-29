//! A photo from a bracketed raw burst at the sensor's full output: every
//! frame aligned to one reference, merged by exposure in linear radiance on
//! the raw mosaic with clipped cells left out, lens shading undone,
//! demosaiced, white balanced and colour corrected, turned upright, and shown through the preview's tone (`isp::Tone`) at the
//! preview's exposure, so the photo looks like the preview with less noise
//! and more detail.

use std::fs::File;
use std::io::Write;

use crate::camera::{Camera, place, turned};
use crate::isp::{self, Rendering, Shader, TONE_RANGE, Tone, lift};

/// Frames are aligned by up to this many cells (2x2 sensor pixels).
const MAX_SHIFT: i32 = 64;
/// A shift is taken when it leaves at most this share of the unlikeness of
/// no shift.
const SHIFT_WORTH: f32 = 0.9;
const QUALITY: u8 = 92;

/// Local tone: dark regions are lifted toward `LIFT_PIVOT` (scene light, 1
/// at the preview's clipping) by `(LIFT_PIVOT / region) ^ LIFT_STRENGTH`, at
/// most `LIFT_MAX` times. A region's light is the brightness in blocks of
/// `LIFT_BLOCK` pixels, smoothed by a guided filter of `LIFT_RADIUS` blocks
/// that keeps edges of more than about `LIFT_EDGE` stops, so a lit window
/// does not lift the wall around it nor darken itself.
const LIFT_PIVOT: f32 = 0.12;
const LIFT_STRENGTH: f32 = 0.7;
const LIFT_MAX: f32 = 8.0;
const LIFT_BLOCK: usize = 16;
const LIFT_RADIUS: usize = 8;
const LIFT_EDGE: f32 = 0.5;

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

    fn at(&self, x: usize, y: usize) -> f32 {
        self.data[y * self.width + x]
    }
}

type Rgb = [Plane; 3];

/// A frame's green per cell over black, which frames are aligned on, and
/// the cells where any sample clipped.
fn green(data: &[u8], stride: usize, camera: &Camera) -> (Plane, Vec<bool>) {
    let (width, height) = (camera.width as usize / 2, camera.height as usize / 2);
    let mut plane = Plane::new(width, height);
    let mut clipped = vec![false; width * height];
    let cell = camera.bayer.cell();
    for y in 0..height {
        let rows = [
            &data[2 * y * stride..][..stride],
            &data[(2 * y + 1) * stride..][..stride],
        ];
        for x in 0..width {
            let raw = cell.map(|(dx, dy)| camera.sample(rows[dy], 2 * x + dx));
            let at = y * width + x;
            clipped[at] = raw.iter().any(|&value| value >= camera.clip);
            plane.data[at] = (raw[1] + raw[2]) * 0.5 - camera.black;
        }
    }
    (plane, clipped)
}

/// Log radiance of the green.
fn guide(green: &Plane, exposure: f32) -> Plane {
    let mut plane = Plane::new(green.width, green.height);
    for (out, &value) in plane.data.iter_mut().zip(&green.data) {
        *out = (1.0 + value.max(0.0) / exposure * 1e4).ln();
    }
    plane
}

fn halve(plane: &Plane) -> Plane {
    let mut out = Plane::new(plane.width / 2, plane.height / 2);
    for y in 0..out.height {
        for x in 0..out.width {
            out.data[y * out.width + x] = 0.25
                * (plane.at(2 * x, 2 * y)
                    + plane.at(2 * x + 1, 2 * y)
                    + plane.at(2 * x, 2 * y + 1)
                    + plane.at(2 * x + 1, 2 * y + 1));
        }
    }
    out
}

fn pyramid(plane: Plane, levels: usize) -> Vec<Plane> {
    let mut out = vec![plane];
    for _ in 1..levels {
        let next = halve(out.last().unwrap());
        out.push(next);
    }
    out
}

/// How unlike `a` and `b` shifted by (`dx`, `dy`) are over the middle of
/// the image: one minus their correlation, 0 for the same picture. Frames
/// of different brackets differ in brightness and contrast wherever their
/// exposures are off from what was asked; correlation leaves both out, so
/// a shift is not taken to make up for them.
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

/// The shift in cells that lays `frame` on `reference`, coarse to fine; no
/// shift unless it makes the two clearly more alike. A frame of noise, as
/// a short exposure in the dark gives, fits some shift a little better by
/// chance, and taking it would smear the photo and bring the edge in.
fn align(reference: &[Plane], frame: &[Plane]) -> (i32, i32) {
    let found = search(reference, frame);
    if found == (0, 0) {
        return found;
    }
    let margin = MAX_SHIFT as usize + 2;
    let (a, b) = (&reference[0], &frame[0]);
    if a.width <= 2 * margin || a.height <= 2 * margin {
        return (0, 0);
    }
    let shifted = unlikeness(a, b, found.0, found.1, margin);
    let still = unlikeness(a, b, 0, 0, margin);
    if shifted < still * SHIFT_WORTH {
        found
    } else {
        (0, 0)
    }
}

fn search(reference: &[Plane], frame: &[Plane]) -> (i32, i32) {
    let levels = reference.len();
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

/// `index` folded back into 0..`length` by whole cells, so a sample keeps
/// its colour.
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

/// Malvar-He-Cutler demosaicing of a linear mosaic whose cells are laid
/// out as `cell` (red, two greens, blue).
fn demosaic(mosaic: &Plane, cell: [(usize, usize); 4]) -> Rgb {
    let (width, height) = (mosaic.width, mosaic.height);
    let mut colour_of = [[1usize; 2]; 2];
    colour_of[cell[0].1][cell[0].0] = 0;
    colour_of[cell[3].1][cell[3].0] = 2;
    // The row of the cell red is on.
    let red_row = cell[0].1;
    let mut rgb: Rgb = [
        Plane::new(width, height),
        Plane::new(width, height),
        Plane::new(width, height),
    ];
    for y in 0..height {
        let rows: [usize; 5] =
            std::array::from_fn(|tap| fold(y as isize + tap as isize - 2, height) * width);
        for x in 0..width {
            let cols: [usize; 5] =
                std::array::from_fn(|tap| fold(x as isize + tap as isize - 2, width));
            let p = |dx: usize, dy: usize| mosaic.data[rows[dy] + cols[dx]];
            let c = p(2, 2);
            let cross = p(2, 1) + p(2, 3) + p(1, 2) + p(3, 2);
            let far = p(2, 0) + p(2, 4) + p(0, 2) + p(4, 2);
            let diagonal = p(1, 1) + p(3, 1) + p(1, 3) + p(3, 3);
            let across = p(1, 2) + p(3, 2);
            let down = p(2, 1) + p(2, 3);
            let far_across = p(0, 2) + p(4, 2);
            let far_down = p(2, 0) + p(2, 4);
            let at = y * width + x;
            let (r, g, b) = match colour_of[y % 2][x % 2] {
                0 | 2 => {
                    let green = (4.0 * c + 2.0 * cross - far) / 8.0;
                    let other = (6.0 * c + 2.0 * diagonal - 1.5 * far) / 8.0;
                    if colour_of[y % 2][x % 2] == 0 {
                        (c, green, other)
                    } else {
                        (other, green, c)
                    }
                }
                _ => {
                    // Green: the colour of the row's neighbours, and the
                    // colour of the column's.
                    let by_row =
                        (5.0 * c + 4.0 * across - diagonal - far_across + 0.5 * far_down) / 8.0;
                    let by_column =
                        (5.0 * c + 4.0 * down - diagonal - far_down + 0.5 * far_across) / 8.0;
                    if y % 2 == red_row {
                        (by_row, c, by_column)
                    } else {
                        (by_column, c, by_row)
                    }
                }
            };
            rgb[0].data[at] = r;
            rgb[1].data[at] = g;
            rgb[2].data[at] = b;
        }
    }
    rgb
}

/// Gains that lift the dark regions of a photo, on a grid of blocks of
/// `LIFT_BLOCK` pixels: `light` is scene light per pixel (1 at clipping).
struct Lift {
    gains: Plane,
}

impl Lift {
    fn new(light: impl Fn(usize) -> f32, width: usize, height: usize) -> Self {
        let (bx, by) = (width.div_ceil(LIFT_BLOCK), height.div_ceil(LIFT_BLOCK));
        let mut sums = vec![0f32; bx * by];
        let mut counts = vec![0f32; bx * by];
        for y in 0..height {
            for x in 0..width {
                let block = y / LIFT_BLOCK * bx + x / LIFT_BLOCK;
                sums[block] += light(y * width + x).max(0.0);
                counts[block] += 1.0;
            }
        }
        let means: Vec<f32> = sums
            .iter()
            .zip(&counts)
            .map(|(sum, count)| sum / count)
            .collect();
        let gains = Plane {
            width: bx,
            height: by,
            data: lift_gains(&means, bx, by, LIFT_RADIUS),
        };
        Self { gains }
    }

    /// The gain at pixel (x, y), bilinear between block centres.
    #[inline]
    fn at(&self, x: usize, y: usize) -> f32 {
        let g = &self.gains;
        let fx = ((x as f32 + 0.5) / LIFT_BLOCK as f32 - 0.5).clamp(0.0, (g.width - 1) as f32);
        let fy = ((y as f32 + 0.5) / LIFT_BLOCK as f32 - 0.5).clamp(0.0, (g.height - 1) as f32);
        let (x0, y0) = (fx as usize, fy as usize);
        let (x1, y1) = ((x0 + 1).min(g.width - 1), (y0 + 1).min(g.height - 1));
        let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
        let top = g.at(x0, y0) * (1.0 - tx) + g.at(x1, y0) * tx;
        let bottom = g.at(x0, y1) * (1.0 - tx) + g.at(x1, y1) * tx;
        top * (1.0 - ty) + bottom * ty
    }
}

/// The gain that lifts each of a `width` x `height` grid of block mean
/// lights (relative to clipping), for the photo and for the preview's
/// coarser grid: log2 of each block's light, smoothed by a guided filter of
/// `radius` blocks guided by itself (flat where the light changes little,
/// edges kept), then raised toward `LIFT_PIVOT`.
pub(crate) fn lift_gains(means: &[f32], width: usize, height: usize, radius: usize) -> Vec<f32> {
    let (bx, by) = (width, height);
    let p = Plane {
        width: bx,
        height: by,
        data: means.iter().map(|mean| mean.max(1e-5).log2()).collect(),
    };
    let blurred = |data: Vec<f32>| box_filter(&data, bx, by, radius);

    let mean = blurred(p.data.clone());
    let mean_sq = blurred(p.data.iter().map(|v| v * v).collect());
    let eps = LIFT_EDGE * LIFT_EDGE;
    let a: Vec<f32> = mean
        .iter()
        .zip(&mean_sq)
        .map(|(m, sq)| {
            let var = (sq - m * m).max(0.0);
            var / (var + eps)
        })
        .collect();
    let b: Vec<f32> = mean.iter().zip(&a).map(|(m, a)| m - a * m).collect();
    let (a, b) = (blurred(a), blurred(b));
    let pivot = LIFT_PIVOT.log2();
    (0..bx * by)
        .map(|i| {
            let region = a[i] * p.data[i] + b[i];
            ((pivot - region).max(0.0) * LIFT_STRENGTH)
                .min(LIFT_MAX.log2())
                .exp2()
        })
        .collect()
}

/// `data` (`width` x `height`) through a box filter of `radius` across and
/// then down, with the edges held. For small grids.
fn box_filter(data: &[f32], width: usize, height: usize, radius: usize) -> Vec<f32> {
    let span = (2 * radius + 1) as f32;
    let index = |i: usize, length: usize| i.saturating_sub(radius).min(length - 1);
    let mut across = vec![0f32; data.len()];
    for y in 0..height {
        let row = &data[y * width..][..width];
        for x in 0..width {
            across[y * width + x] = (0..=2 * radius)
                .map(|i| row[index(x + i, width)])
                .sum::<f32>()
                / span;
        }
    }
    let mut down = vec![0f32; data.len()];
    for y in 0..height {
        for x in 0..width {
            down[y * width + x] = (0..=2 * radius)
                .map(|i| across[index(y + i, height) * width + x])
                .sum::<f32>()
                / span;
        }
    }
    down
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
    let started = std::time::Instant::now();
    let (width, height) = (camera.width as usize, camera.height as usize);
    let (cells_x, cells_y) = (width / 2, height / 2);
    let levels = 5;
    // The reference: the first frame of the middle group, taken in the
    // middle of the burst.
    let middle = &groups[groups.len() / 2];
    let reference = pyramid(
        guide(&green(&middle.frames[0], stride, camera).0, middle.exposure),
        levels,
    );

    // Radiance on the mosaic, and the weight of each cell.
    let mut numerator = Plane::new(width, height);
    let mut weights = vec![0f32; cells_x * cells_y];
    let mut shortest_clipped = vec![false; cells_x * cells_y];
    let shortest = groups
        .iter()
        .map(|group| group.exposure)
        .fold(f32::MAX, f32::min);
    for group in groups {
        let mut sum = Plane::new(width, height);
        let mut clipped = vec![false; cells_x * cells_y];
        for frame in &group.frames {
            let (frame_green, clip) = green(frame, stride, camera);
            let (dx, dy) = align(
                &reference,
                &pyramid(guide(&frame_green, group.exposure), levels),
            );
            for y in 0..height {
                let sy = fold(y as isize + 2 * dy as isize, height);
                let row = &frame[sy * stride..][..stride];
                let out = &mut sum.data[y * width..][..width];
                for (x, value) in out.iter_mut().enumerate() {
                    *value += camera.sample(row, fold(x as isize + 2 * dx as isize, width))
                        - camera.black;
                }
            }
            for y in 0..cells_y {
                let sy = (y as i32 + dy).clamp(0, cells_y as i32 - 1) as usize;
                for x in 0..cells_x {
                    let sx = (x as i32 + dx).clamp(0, cells_x as i32 - 1) as usize;
                    clipped[y * cells_x + x] |= clip[sy * cells_x + sx];
                }
            }
        }
        // Each group in the same radiance units; longer exposures count
        // more where they hold (better signal to noise), none where clipped.
        let count = group.frames.len() as f32;
        let weight = group.exposure * count;
        for y in 0..height {
            for x in 0..width {
                if clipped[y / 2 * cells_x + x / 2] {
                    continue;
                }
                let at = y * width + x;
                numerator.data[at] += sum.data[at] / (count * group.exposure) * weight;
            }
        }
        for (cell, &clip) in weights.iter_mut().zip(&clipped) {
            if !clip {
                *cell += weight;
            }
        }
        if group.exposure == shortest {
            shortest_clipped = clipped;
        }
    }
    // Clipped in every group: at least the shortest group's clip level.
    // The rest is lifted by the lens shading of its colour.
    let level = (camera.clip - camera.black) / shortest;
    let cell = camera.bayer.cell();
    let mut channel_of = [[1usize; 2]; 2];
    channel_of[cell[0].1][cell[0].0] = 0;
    channel_of[cell[3].1][cell[3].0] = 2;
    let mut shader = Shader::new(cells_x);
    for y in 0..height {
        if y % 2 == 0 {
            shader.row(&rendering.shading, y / 2, cells_y);
        }
        for x in 0..width {
            let weight = weights[y / 2 * cells_x + x / 2];
            let value = &mut numerator.data[y * width + x];
            *value = if weight > 0.0 {
                *value / weight * shader.at(x / 2)[channel_of[y % 2][x % 2]]
            } else {
                level
            };
        }
    }
    let rgb = demosaic(&numerator, camera.bayer.cell());
    drop(numerator);
    let merged = started.elapsed();

    // White balance, the preview's digital gain, the matrix, the tone the
    // preview shows, and light sources held white. Radiance is raw codes
    // per exposure; the tone takes light relative to clipping at the
    // preview's exposure `base`.
    let [wr, wg, wb] = rendering.wb;
    let m = rendering.ccm;
    let scale = base / (1023.0 - camera.black);
    let tone = Tone::new();
    let lift_map = Lift::new(
        |at| {
            (rgb[0].data[at] * wr + 2.0 * rgb[1].data[at] * wg + rgb[2].data[at] * wb) / 4.0 * scale
        },
        width,
        height,
    );
    let (out_width, out_height) = turned(width, height, camera.rotation);
    let mut pixels = vec![0u8; out_width * out_height * 3];
    for y in 0..height {
        for x in 0..width {
            let at = y * width + x;
            let gain = lift_map.at(x, y);
            let [r, g, b] = [
                rgb[0].data[at] * wr,
                rgb[1].data[at] * wg,
                rgb[2].data[at] * wb,
            ]
            .map(|value| lift(value * scale * gain, digital));
            let colour = if shortest_clipped[y / 2 * cells_x + x / 2] {
                [TONE_RANGE; 3]
            } else {
                [
                    m[0] * r + m[1] * g + m[2] * b,
                    m[3] * r + m[4] * g + m[5] * b,
                    m[6] * r + m[7] * g + m[8] * b,
                ]
            };
            // Never mirrored: the preview is, for framing, but a photo keeps
            // the scene as it is, text readable.
            let (ox, oy) = place(x, y, width, height, camera.rotation, false);
            let pixel = (oy * out_width + ox) * 3;
            pixels[pixel..pixel + 3].copy_from_slice(&tone.display(colour));
        }
    }
    drop(rgb);
    let (mut pixels, out_width, out_height) = crop(pixels, out_width, out_height, zoom);
    anchor_levels(&mut pixels);
    let (pixels, out_width, out_height) = match size {
        Some(size) => fit(pixels, out_width, out_height, size),
        None => (pixels, out_width, out_height),
    };
    let mut file = std::io::BufWriter::new(out);
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut file, QUALITY)
        .encode(
            &pixels,
            out_width as u32,
            out_height as u32,
            image::ExtendedColorType::Rgb8,
        )
        .map_err(std::io::Error::other)?;
    file.flush()?;
    eprintln!(
        "braun: {} photo ({out_width}x{out_height}) from {} frames: merged {:.1} s, done {:.1} s",
        camera.name,
        groups.iter().map(|group| group.frames.len()).sum::<usize>(),
        merged.as_secs_f32(),
        started.elapsed().as_secs_f32()
    );
    Ok(())
}

/// The middle `1 / zoom` of an RGB image, as the preview showed it.
fn crop(image: Vec<u8>, width: usize, height: usize, zoom: f32) -> (Vec<u8>, usize, usize) {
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
fn fit(image: Vec<u8>, width: usize, height: usize, size: (u32, u32)) -> (Vec<u8>, usize, usize) {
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

/// The share of pixels left at or below black, and at or above white.
const LEVELS_BLACK_SHARE: f32 = 0.005;
const LEVELS_WHITE_SHARE: f32 = 0.002;
/// The most black is pulled down and the least white is stretched to.
const LEVELS_MOST_BLACK: f32 = 32.0;
const LEVELS_LEAST_WHITE: f32 = 200.0;

/// The luma codes `anchor_levels` takes to black and to white, from a
/// histogram of luma codes: (0, 255) for an empty one.
pub(crate) fn level_points(histogram: &[u64; 256]) -> (f32, f32) {
    let total: u64 = histogram.iter().sum();
    if total == 0 {
        return (0.0, 255.0);
    }
    let find = |share: f32, from_top: bool| {
        let target = (total as f32 * share) as u64;
        let mut seen = 0;
        for index in 0..256 {
            let code = if from_top { 255 - index } else { index };
            seen += histogram[code];
            if seen > target {
                return code as f32;
            }
        }
        if from_top { 0.0 } else { 255.0 }
    };
    (
        find(LEVELS_BLACK_SHARE, false).min(LEVELS_MOST_BLACK),
        find(LEVELS_WHITE_SHARE, true).max(LEVELS_LEAST_WHITE),
    )
}

/// The luma code `luma` after `anchor_levels` with points `black` and
/// `white`.
pub(crate) fn levelled(luma: f32, black: f32, white: f32) -> f32 {
    let fade = (1.0 - luma / white).max(0.0);
    (luma - black * fade * fade) * 255.0 / white
}

/// Anchors the photo's blacks and whites: the darkest `LEVELS_BLACK_SHARE`
/// of pixels goes to black and the brightest `LEVELS_WHITE_SHARE` to white,
/// so lifted shadows keep a true black and a dull scene a true white. The
/// black is pulled out most near black and less toward white, so the lifted
/// mid tones keep most of their lift. Each pixel is scaled by its luma's
/// change, so its colour keeps its saturation.
fn anchor_levels(pixels: &mut [u8]) {
    let mut histogram = [0u64; 256];
    for pixel in pixels.as_chunks::<3>().0.iter().step_by(7) {
        let luma = (pixel[0] as u32 + 2 * pixel[1] as u32 + pixel[2] as u32 + 2) / 4;
        histogram[luma as usize] += 1;
    }
    let (black, white) = level_points(&histogram);
    let mut table = [0u8; 256];
    for (code, slot) in table.iter_mut().enumerate() {
        *slot = levelled(code as f32, black, white)
            .round()
            .clamp(0.0, 255.0) as u8;
    }
    // Scale each pixel by its luma's change: pulling out black on each
    // channel would stretch the colour of dark pixels apart.
    for pixel in pixels.as_chunks_mut::<3>().0.iter_mut() {
        let luma = (pixel[0] as u32 + 2 * pixel[1] as u32 + pixel[2] as u32 + 2) / 4;
        if luma == 0 {
            continue;
        }
        let ratio = table[luma as usize] as f32 / luma as f32;
        for value in pixel.iter_mut() {
            *value = (*value as f32 * ratio).round().min(255.0) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchor_levels_pulls_lifted_black_down_and_stretches_white() {
        // Luma 24 to 210: a lifted black, a dull white.
        let mut pixels: Vec<u8> = (0..3000).map(|at| (24 + (at / 3) % 187) as u8).collect();
        anchor_levels(&mut pixels);
        let low = *pixels.iter().min().unwrap();
        let high = *pixels.iter().max().unwrap();
        // The black fades out toward white, so it lands near, not at, 0.
        assert!(low <= 10, "black {low}");
        assert!(high >= 250, "white {high}");
        // Already full range: left as it is.
        let mut full: Vec<u8> = (0..3000).map(|at| ((at / 3) % 256) as u8).collect();
        let before = full.clone();
        anchor_levels(&mut full);
        let most = full
            .iter()
            .zip(&before)
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap();
        assert!(most <= 2, "moved {most}");
    }

    #[test]
    fn anchor_levels_keeps_a_dark_colour_s_balance() {
        // A dull grey field with one dark red pixel.
        let mut pixels: Vec<u8> = (0..3000).map(|at| (24 + (at / 3) % 187) as u8).collect();
        pixels[0..3].copy_from_slice(&[60, 30, 30]);
        anchor_levels(&mut pixels);
        let [r, g, b] = [pixels[0], pixels[1], pixels[2]].map(f32::from);
        assert!(
            (r / g - 2.0).abs() < 0.1 && (g - b).abs() <= 1.0,
            "{r} {g} {b}"
        );
    }

    #[test]
    fn box_filter_keeps_a_flat_grid_and_averages_a_step() {
        let flat = box_filter(&[2.0; 30], 6, 5, 2);
        assert!(flat.iter().all(|v| (v - 2.0).abs() < 1e-6));
        // A step across: the middle of a span of 5 straddling it.
        let step: Vec<f32> = (0..10).map(|x| if x < 5 { 0.0 } else { 5.0 }).collect();
        let out = box_filter(&step, 10, 1, 2);
        assert!((out[4] - 2.0).abs() < 1e-6);
        assert!(out[0].abs() < 1e-6 && (out[9] - 5.0).abs() < 1e-6);
    }

    #[test]
    fn lift_raises_the_dark_side_and_keeps_the_edge() {
        // A dark half and a bright half, far apart in light.
        let (w, h) = (256, 64);
        let light = |at: usize| if at % w < w / 2 { 0.005 } else { 0.5 };
        let lift = Lift::new(light, w, h);
        let dark = lift.at(20, 32);
        assert!(
            (dark - LIFT_MAX).abs() < 0.05 * LIFT_MAX,
            "dark gain {dark}"
        );
        assert!((lift.at(236, 32) - 1.0).abs() < 1e-3);
        // Two blocks into the bright side the gain is about 1 again:
        // the dark side's lift does not spread over the edge.
        assert!(lift.at(w / 2 + 2 * LIFT_BLOCK, 32) < 1.1);
    }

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

    const W: usize = 640;
    const H: usize = 480;

    #[test]
    fn align_finds_a_shift_through_a_different_exposure() {
        let reference = plane(W, H, |x, y| scene(x + 20, y + 20) + 0.05 * noise(1, x, y));
        // The same scene moved by (7, -5) cells, at half the contrast and
        // brighter, as a bracket whose exposure is off.
        let frame = plane(W, H, |x, y| {
            0.5 * scene(x + 13, y + 25) + 2.0 + 0.05 * noise(2, x, y)
        });
        assert_eq!(align(&pyramid(reference, 5), &pyramid(frame, 5)), (7, -5));
    }

    #[test]
    fn align_keeps_noise_where_it_is() {
        // Nothing but noise, as a lens on the table or a short exposure in
        // the dark.
        for seed in 0..8 {
            let reference = plane(W, H, |x, y| noise(seed, x, y));
            let frame = plane(W, H, |x, y| noise(seed + 100, x, y));
            assert_eq!(align(&pyramid(reference, 5), &pyramid(frame, 5)), (0, 0));
        }
    }

    #[test]
    fn fit_takes_the_middle_at_the_aspect_ratio() {
        // Portrait 3:4 to landscape 4:3 keeps the middle rows, all columns.
        let (pixels, width, height) = fit(ramp(30, 40), 30, 40, (30, 22));
        assert_eq!((width, height), (30, 22));
        assert_eq!(pixels.len(), 30 * 22 * 3);
        assert_eq!(&pixels[..3], &[0, 9, 0]);
        // Same aspect ratio and size: unchanged.
        let image = ramp(40, 30);
        assert_eq!(fit(image.clone(), 40, 30, (40, 30)), (image, 40, 30));
        // Scaled down.
        let (pixels, width, height) = fit(ramp(40, 30), 40, 30, (20, 15));
        assert_eq!((width, height, pixels.len()), (20, 15, 20 * 15 * 3));
    }
}
