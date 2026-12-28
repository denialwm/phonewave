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
/// A sample is a defect (a hot or stuck pixel) when it stands this far over
/// black above every one of its eight neighbours of its colour, times that
/// brightest neighbour's level over black, plus `DEFECT_FLOOR` codes.
const DEFECT_RATIO: f32 = 3.0;
const DEFECT_FLOOR: f32 = 48.0;
/// Colour noise reduction: the colour (red and blue against green) is
/// smoothed by two box filters of this radius in pixels; the brightness is
/// left as it is.
const CHROMA_RADIUS: usize = 6;
/// The colour noise at a brightness: the local colour variance that this
/// share of the samples in its band of brightness stay under (the flattest
/// parts of the image), times `NOISE_SCALE`. Colour that varies more than
/// the noise is texture and is kept, in proportion to how far it exceeds it.
const NOISE_SHARE: f32 = 0.3;
const NOISE_SCALE: f32 = 3.0;
/// Colour is smoothed fully within this many cells of a cell that some
/// exposures clipped and others did not.
const MIXED_REACH: usize = 2;
/// A band needs this many samples (one pixel in 16) to measure its noise.
const NOISE_SAMPLES: usize = 64;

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

/// The sensor's defects in `frame`: samples far brighter than all eight
/// neighbours of their colour, as a hot pixel is in every frame and real
/// detail, which the lens spreads over more than one sample, is not.
fn defects(frame: &[u8], stride: usize, camera: &Camera) -> Vec<bool> {
    let (width, height) = (camera.width as usize, camera.height as usize);
    let mut map = vec![false; width * height];
    let black = camera.black;
    for y in 2..height.saturating_sub(2) {
        let rows = [
            &frame[(y - 2) * stride..][..stride],
            &frame[y * stride..][..stride],
            &frame[(y + 2) * stride..][..stride],
        ];
        for x in 2..width - 2 {
            let value = camera.sample(rows[1], x) - black;
            if value < DEFECT_FLOOR {
                continue;
            }
            let mut brightest = f32::MIN;
            for (r, row) in rows.iter().enumerate() {
                for sx in [x - 2, x, x + 2] {
                    if r == 1 && sx == x {
                        continue;
                    }
                    brightest = brightest.max(camera.sample(row, sx) - black);
                }
            }
            if value > DEFECT_RATIO * brightest.max(0.0) + DEFECT_FLOOR {
                map[y * width + x] = true;
            }
        }
    }
    map
}

/// The mean over black of the four nearest samples of the colour of the
/// one at (`x`, `y`), in its row and column, standing in for a defect.
fn mend(frame: &[u8], stride: usize, camera: &Camera, x: usize, y: usize) -> f32 {
    let (width, height) = (camera.width as usize, camera.height as usize);
    let at = |sx: usize, sy: usize| camera.sample(&frame[sy * stride..][..stride], sx);
    let left = at(fold(x as isize - 2, width), y);
    let right = at(fold(x as isize + 2, width), y);
    let up = at(x, fold(y as isize - 2, height));
    let down = at(x, fold(y as isize + 2, height));
    (left + right + up + down) / 4.0 - camera.black
}

/// `plane` through a box filter of `radius` across and then down, with the
/// edges held. The pass down runs along rows, keeping column sums and the
/// last rows it read, so it streams through memory as the pass across does.
fn box_blur(plane: &mut Plane, radius: usize) {
    let (width, height) = (plane.width, plane.height);
    let span = (2 * radius + 1) as f32;
    let mut line = vec![0f32; width];
    for row in plane.data.chunks_exact_mut(width) {
        let mut sum = 0f32;
        for i in 0..=2 * radius {
            sum += row[i.saturating_sub(radius).min(width - 1)];
        }
        for (i, slot) in line.iter_mut().enumerate() {
            *slot = sum / span;
            sum += row[(i + radius + 1).min(width - 1)] - row[i.saturating_sub(radius)];
        }
        row.copy_from_slice(&line);
    }
    // The rows the window has passed, as they were before they were
    // overwritten: row y is kept at slot y % kept.
    let kept = 2 * radius + 2;
    let mut old = vec![0f32; kept * width];
    let mut sums = vec![0f32; width];
    for i in 0..=2 * radius {
        let y = i.saturating_sub(radius).min(height - 1);
        for (sum, value) in sums.iter_mut().zip(&plane.data[y * width..][..width]) {
            *sum += value;
        }
    }
    for y in 0..height {
        for (slot, sum) in line.iter_mut().zip(&sums) {
            *slot = sum / span;
        }
        let at = y * width;
        old[y % kept * width..][..width].copy_from_slice(&plane.data[at..][..width]);
        let into = (y + radius + 1).min(height - 1) * width;
        let out = y.saturating_sub(radius) % kept * width;
        for x in 0..width {
            sums[x] += plane.data[into + x] - old[out + x];
        }
        plane.data[at..][..width].copy_from_slice(&line);
    }
}

/// Colour noise reduction on white-balanced linear RGB: the colour, red
/// and blue against green, is smoothed where it varies no more than the
/// noise at its brightness, and the brightness is kept. Left as it is,
/// noise in the dark comes out purple, as red and blue are lifted more than
/// green and what goes under black is cut off. Colour that varies more than
/// the noise, such as grass in the sun or a coloured edge, is kept, so the
/// smoothing is strong in the dark and light in bright light. `clipped`
/// marks the cells (2x2 pixels, `cells_x` across) with no measured colour;
/// they are left out of the smoothing, so their false colour does not
/// spread.
fn smooth_colour(rgb: &mut Rgb, radius: usize, clipped: &[bool], cells_x: usize, mixed: &[bool]) {
    let (width, height) = (rgb[1].width, rgb[1].height);
    let mut weight = Plane::new(width, height);
    // Where some exposures clipped, the colour is not to be trusted (the
    // groups' alignment differs a little at the edges of what clipped, and
    // demosaicing fringes them): within `MIXED_REACH` cells of such a cell the
    // colour is smoothed fully, whatever it looks like.
    let cells_y = height / 2;
    let mut near = vec![false; cells_x * cells_y];
    for cy in 0..cells_y {
        for cx in 0..cells_x {
            if mixed[cy * cells_x + cx] {
                for ny in cy.saturating_sub(MIXED_REACH)..(cy + MIXED_REACH + 1).min(cells_y) {
                    near[ny * cells_x + cx.saturating_sub(MIXED_REACH)
                        ..ny * cells_x + (cx + MIXED_REACH + 1).min(cells_x)]
                        .fill(true);
                }
            }
        }
    }
    // Red becomes the colour against green and blue the other one, each
    // weighted; green becomes the brightness.
    for y in 0..height {
        for x in 0..width {
            let at = y * width + x;
            let (r, g, b) = (rgb[0].data[at], rgb[1].data[at], rgb[2].data[at]);
            let w = if clipped[y / 2 * cells_x + x / 2] {
                0.0
            } else {
                1.0
            };
            rgb[0].data[at] = (r - g) * w;
            rgb[1].data[at] = (r + 2.0 * g + b) / 4.0;
            rgb[2].data[at] = (b - g) * w;
            weight.data[at] = w;
        }
    }
    box_blur(&mut weight, radius);
    box_blur(&mut weight, radius);
    // Half-stop bands of brightness.
    let band = |luma: f32| (2.0 * luma.max(1e-6).log2()).floor() as i32;
    for c in [0, 2] {
        let original = rgb[c].data.clone();
        let mut squares = Plane {
            width,
            height,
            data: original.iter().map(|v| v * v).collect(),
        };
        for plane in [&mut rgb[c], &mut squares] {
            box_blur(plane, radius);
            box_blur(plane, radius);
        }
        let moments = |at: usize| {
            let w = weight.data[at];
            let mean = rgb[c].data[at] / w;
            (mean, (squares.data[at] / w - mean * mean).max(0.0))
        };
        let mut bands: std::collections::BTreeMap<i32, Vec<f32>> = Default::default();
        for y in (0..height).step_by(4) {
            for x in (0..width).step_by(4) {
                let at = y * width + x;
                if weight.data[at] > 0.5 && !clipped[y / 2 * cells_x + x / 2] {
                    bands
                        .entry(band(rgb[1].data[at]))
                        .or_default()
                        .push(moments(at).1);
                }
            }
        }
        let mut noise: std::collections::BTreeMap<i32, f32> = bands
            .into_iter()
            .filter(|(_, samples)| samples.len() >= NOISE_SAMPLES)
            .map(|(b, mut samples)| {
                let k = ((samples.len() - 1) as f32 * NOISE_SHARE) as usize;
                (
                    b,
                    *samples.select_nth_unstable_by(k, f32::total_cmp).1 * NOISE_SCALE,
                )
            })
            .collect();
        // Noise grows with the signal: a band's is no more than that of any
        // brighter band, which also keeps texture in one band from passing
        // for noise.
        let mut least = f32::MAX;
        for value in noise.values_mut().rev() {
            least = least.min(*value);
            *value = least;
        }
        // A table from the darkest measured band to the brightest; bands in
        // between that had too few samples take the next darker one's, and
        // bands outside it the nearest end's.
        let first = noise.keys().next().copied().unwrap_or(0);
        let last = noise.keys().next_back().copied().unwrap_or(0);
        let mut table = Vec::with_capacity((last - first + 1) as usize);
        let mut value = f32::INFINITY;
        for b in first..=last {
            if let Some(&measured) = noise.get(&b) {
                value = measured;
            }
            table.push(value);
        }
        let noise_at = |luma: f32| table[(band(luma).clamp(first, last) - first) as usize];
        let mut out = vec![0f32; width * height];
        for y in 0..height {
            for x in 0..width {
                let at = y * width + x;
                if weight.data[at] <= 1e-3 {
                    continue;
                }
                let (mean, variance) = moments(at);
                if clipped[y / 2 * cells_x + x / 2] {
                    out[at] = mean;
                    continue;
                }
                let n = noise_at(rgb[1].data[at]);
                let keep = if near[y / 2 * cells_x + x / 2] {
                    0.0
                } else if variance > n {
                    (variance - n) / variance
                } else {
                    0.0
                };
                out[at] = mean + keep * (original[at] - mean);
            }
        }
        rgb[c].data = out;
    }
    for at in 0..width * height {
        let (du, dv) = (rgb[0].data[at], rgb[2].data[at]);
        let green = rgb[1].data[at] - (du + dv) / 4.0;
        rgb[0].data[at] = green + du;
        rgb[1].data[at] = green;
        rgb[2].data[at] = green + dv;
    }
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
    // Cells that some group clipped: with `shortest_clipped`, those clipped
    // in some groups but not all.
    let mut mixed = vec![false; cells_x * cells_y];
    let shortest = groups
        .iter()
        .map(|group| group.exposure)
        .fold(f32::MAX, f32::min);
    // Defects from the longest exposure, where hot pixels stand out most;
    // they are mended in every frame before it is laid on the reference.
    let longest = groups
        .iter()
        .max_by(|a, b| a.exposure.total_cmp(&b.exposure))
        .expect("a burst has frames");
    let defect = defects(&longest.frames[0], stride, camera);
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
                    let sx = fold(x as isize + 2 * dx as isize, width);
                    *value += if defect[sy * width + sx] {
                        mend(frame, stride, camera, sx, sy)
                    } else {
                        camera.sample(row, sx) - camera.black
                    };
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
        for (any, &clip) in mixed.iter_mut().zip(&clipped) {
            *any |= clip;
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
    let mut rgb = demosaic(&numerator, camera.bayer.cell());
    drop(numerator);
    for (plane, gain) in rgb.iter_mut().zip(rendering.wb) {
        for value in &mut plane.data {
            *value *= gain;
        }
    }
    smooth_colour(&mut rgb, CHROMA_RADIUS, &shortest_clipped, cells_x, &mixed);
    let merged = started.elapsed();

    // White balance, the preview's digital gain, the matrix, the tone the
    // preview shows, and light sources held white. Radiance is raw codes
    // per exposure; the tone takes light relative to clipping at the
    // preview's exposure `base`.
    let m = rendering.ccm;
    let scale = base / (1023.0 - camera.black);
    let tone = Tone::new();
    let (out_width, out_height) = turned(width, height, camera.rotation);
    let mut pixels = vec![0u8; out_width * out_height * 3];
    for y in 0..height {
        for x in 0..width {
            let at = y * width + x;
            let [r, g, b] = [rgb[0].data[at], rgb[1].data[at], rgb[2].data[at]]
                .map(|value| lift(value * scale, digital));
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
    let (pixels, out_width, out_height) = crop(pixels, out_width, out_height, zoom);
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

#[cfg(test)]
mod tests {
    use super::*;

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
    #[test]
    fn box_blur_keeps_a_flat_plane_and_its_mean() {
        let mut flat = plane(30, 20, |_, _| 0.25);
        box_blur(&mut flat, 4);
        assert!(flat.data.iter().all(|value| (value - 0.25).abs() < 1e-5));
        let mut ramp = plane(30, 20, |x, _| x as f32);
        box_blur(&mut ramp, 3);
        assert!((ramp.at(15, 10) - 15.0).abs() < 1e-3);
    }

    #[test]
    fn smooth_colour_keeps_brightness_and_evens_out_colour_noise() {
        let (w, h) = (40, 30);
        let mut rgb = [
            plane(w, h, |x, y| 0.5 + if (x + y) % 2 == 0 { 0.1 } else { -0.1 }),
            plane(w, h, |_, _| 0.5),
            plane(w, h, |x, y| 0.5 + if (x + y) % 2 == 0 { -0.1 } else { 0.1 }),
        ];
        let luma = |rgb: &Rgb, at: usize| {
            (rgb[0].data[at] + 2.0 * rgb[1].data[at] + rgb[2].data[at]) / 4.0
        };
        let before: Vec<f32> = (0..w * h).map(|at| luma(&rgb, at)).collect();
        smooth_colour(
            &mut rgb,
            3,
            &vec![false; (w / 2) * (h / 2)],
            w / 2,
            &vec![false; (w / 2) * (h / 2)],
        );
        for (at, value) in before.iter().enumerate() {
            assert!((luma(&rgb, at) - value).abs() < 1e-5);
        }
        let middle = 15 * w + 20;
        assert!((rgb[0].data[middle] - rgb[1].data[middle]).abs() < 0.02);
        assert!((rgb[2].data[middle] - rgb[1].data[middle]).abs() < 0.02);
    }

    #[test]
    fn smooth_colour_keeps_colour_that_varies_more_than_the_noise() {
        // At one brightness: faint colour noise on the left, strong colour
        // stripes on the right. The noise goes; the stripes stay.
        let (w, h) = (64, 64);
        let colour = |x: usize, y: usize| {
            if x < w / 2 {
                if (x + y) % 2 == 0 { 0.02 } else { -0.02 }
            } else if x / 8 % 2 == 0 {
                0.2
            } else {
                -0.2
            }
        };
        let mut rgb = [
            plane(w, h, |x, y| 0.5 + colour(x, y)),
            plane(w, h, |_, _| 0.5),
            plane(w, h, |x, y| 0.5 - colour(x, y)),
        ];
        let none = vec![false; (w / 2) * (h / 2)];
        smooth_colour(&mut rgb, 3, &none, w / 2, &none);
        let at = |x: usize, y: usize| y * w + x;
        let red_less_green = |x, y| rgb[0].data[at(x, y)] - rgb[1].data[at(x, y)];
        assert!(red_less_green(12, 32).abs() < 0.005);
        assert!(red_less_green(13, 32).abs() < 0.005);
        assert!(red_less_green(36, 32) > 0.15);
        assert!(red_less_green(44, 32) < -0.15);
    }

    #[test]
    fn box_blur_matches_a_plain_box_filter() {
        let (w, h, r) = (23, 17, 3);
        let mut fast = plane(w, h, |x, y| ((x * 7 + y * 13) % 11) as f32);
        let source = fast.clone();
        box_blur(&mut fast, r);
        let clampx = |i: isize| i.clamp(0, w as isize - 1) as usize;
        let clampy = |i: isize| i.clamp(0, h as isize - 1) as usize;
        let mut across = source.clone();
        for y in 0..h {
            for x in 0..w {
                let sum: f32 = (-(r as isize)..=r as isize)
                    .map(|d| source.at(clampx(x as isize + d), y))
                    .sum();
                across.data[y * w + x] = sum / (2 * r + 1) as f32;
            }
        }
        for y in 0..h {
            for x in 0..w {
                let sum: f32 = (-(r as isize)..=r as isize)
                    .map(|d| across.at(x, clampy(y as isize + d)))
                    .sum();
                assert!((fast.at(x, y) - sum / (2 * r + 1) as f32).abs() < 1e-4);
            }
        }
    }

    #[test]
    fn smooth_colour_keeps_clipped_colour_from_spreading() {
        let (w, h) = (40, 30);
        // Left half clipped, with a false magenta; right half grey.
        let clipped: Vec<bool> = (0..(w / 2) * (h / 2))
            .map(|c| c % (w / 2) < w / 4)
            .collect();
        let mut rgb = [
            plane(w, h, |x, _| if x < w / 2 { 4.0 } else { 0.5 }),
            plane(w, h, |x, _| if x < w / 2 { 1.0 } else { 0.5 }),
            plane(w, h, |x, _| if x < w / 2 { 4.0 } else { 0.5 }),
        ];
        smooth_colour(
            &mut rgb,
            4,
            &clipped,
            w / 2,
            &vec![false; (w / 2) * (h / 2)],
        );
        let at = 15 * w + w / 2 + 1;
        assert!((rgb[0].data[at] - rgb[1].data[at]).abs() < 1e-4);
        assert!((rgb[2].data[at] - rgb[1].data[at]).abs() < 1e-4);
    }
}
