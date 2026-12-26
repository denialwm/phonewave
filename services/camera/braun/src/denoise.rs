//! Spatial noise reduction after tone mapping. Use the same cross-shaped
//! neighbourhood for RGB photos and BGRA previews. Only previews can
//! average a pair of consecutive frames after focus settles.

use crate::isp::Exposure;

#[derive(Default)]
pub struct Filter {
    rows: Vec<u8>,
}

impl Filter {
    /// Process in place. Keep the two original rows needed by the stencil,
    /// leaving the one-pixel border and any alpha channel alone.
    pub fn apply<const N: usize>(&mut self, pixels: &mut [u8], width: usize, exposure: Exposure) {
        assert!(N == 3 || N == 4);
        let stride = width * N;
        if width < 3 || pixels.len() < stride * 3 {
            return;
        }
        self.rows.resize(2 * stride, 0);
        let (mut above, mut row) = self.rows.split_at_mut(stride);
        above.copy_from_slice(&pixels[..stride]);
        let mut rest = &mut pixels[stride..];
        // One increment per stop. A photo already has the benefit of the
        // aligned burst, so give it a narrower range than a single frame.
        let stops = (exposure.gain * exposure.digital)
            .log2()
            .clamp(0., 6.)
            .round() as i16;
        let strength = if N == 3 { 4 + 2 * stops } else { 8 + 3 * stops };
        while rest.len() >= 2 * stride {
            let (dst, tail) = rest.split_at_mut(stride);
            row.copy_from_slice(dst);
            filter_row::<N>(above, row, &tail[..stride], dst, strength);
            std::mem::swap(&mut above, &mut row);
            rest = tail;
        }
    }
}

/// One unblended preview frame. Never feed the average back into the
/// history, so small movements cannot leave a multi-frame trail.
#[derive(Default)]
pub(crate) struct Pair {
    last: Vec<u8>,
}

impl Pair {
    pub(crate) fn reset(&mut self) {
        self.last.clear();
    }

    pub(crate) fn blend(&mut self, pixels: &mut [u8], exposure: Exposure) {
        let gain = exposure.gain * exposure.digital;
        if gain < 2. {
            self.reset();
            return;
        }
        if self.last.len() != pixels.len() {
            self.reset();
            self.last.extend_from_slice(pixels);
            return;
        }
        let limit = (6. + gain.min(12.)) as u8;
        for (pixel, previous) in pixels
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(self.last.as_chunks_mut::<4>().0)
        {
            let old = std::mem::replace(previous, *pixel);
            // Reject motion and changes in colour even at equal luminance.
            let change = pixel[0]
                .abs_diff(old[0])
                .max(pixel[1].abs_diff(old[1]))
                .max(pixel[2].abs_diff(old[2]));
            if change <= limit {
                for c in 0..3 {
                    pixel[c] = pixel[c].midpoint(old[c]);
                }
            }
        }
    }
}

fn filter_row<const N: usize>(
    above: &[u8],
    row: &[u8],
    below: &[u8],
    dst: &mut [u8],
    strength: i16,
) {
    let width = row.len() / N;
    let above = above.as_chunks::<N>().0;
    let below = below.as_chunks::<N>().0;
    let row = row.as_chunks::<N>().0;
    let dst = dst.as_chunks_mut::<N>().0;
    assert!(above.len() == width && below.len() == width && dst.len() == width);
    for x in 1..width - 1 {
        let p = row[x];
        let mut range = 0u8;
        let mut delta = [0i16; N];
        for c in 0..N {
            let (a, b, l, r) = (above[x][c], below[x][c], row[x - 1][c], row[x + 1][c]);
            // Test every channel so a colour boundary at constant luminance
            // is protected too. The deltas are four times (mean - centre).
            // Measure from the centre so thin lines are edges too.
            let lo = a.min(b).min(l).min(r);
            let hi = a.max(b).max(l).max(r);
            range = range
                .max(p[c].saturating_sub(lo))
                .max(hi.saturating_sub(p[c]));
            delta[c] =
                i16::from(a) + i16::from(b) + i16::from(l) + i16::from(r) - 4 * i16::from(p[c]);
        }
        // Approximate Y with (R + 2G + B)/4. Fade both weights across
        // edges, smoothing chroma more aggressively, especially in shadows.
        let y = (delta[0] + 2 * delta[1] + delta[2] + 2) >> 2;
        let shadow = (255 - i16::from(p[1])) >> 5;
        // Grant a small noise allowance before fading out at edges.
        let edge = (i16::from(range) - strength).max(0) >> 2;
        let weight = (strength + shadow - edge).clamp(0, 24);
        let luma = (weight / 2 - (y.abs() >> 4)).max(0);
        // At higher gains isolated colour noise can itself trip the edge
        // gate. Give chroma a wider transition while leaving the original
        // luma correction and strong colour boundaries alone.
        let extra = (strength / 2).min(12);
        let weight = (weight + extra.min((96 - i16::from(range)).max(0) >> 2)).min(28);
        if N == 4 {
            dst[x][3] = p[3];
        }
        for c in 0..3 {
            // Weights in 32nds. The largest product is 28 * 1020.
            let correction = (delta[c] * weight + y * (luma - weight) + 64) >> 7;
            dst[x][c] = (i16::from(p[c]) + correction).clamp(0, 255) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const LOW: Exposure = Exposure {
        lines: 100,
        gain: 1.,
        digital: 1.,
    };
    const HIGH: Exposure = Exposure {
        lines: 3000,
        gain: 16.,
        digital: 2.,
    };

    #[test]
    fn blend_uses_only_the_last_frame_and_rejects_motion() {
        let mut pair = Pair::default();
        let mut run = |mut p: [u8; 4]| {
            pair.blend(&mut p, HIGH);
            p
        };
        assert_eq!(run([50; 4]), [50; 4]);
        assert_eq!(run([60; 4]), [55, 55, 55, 60]);
        assert_eq!(run([70; 4]), [65, 65, 65, 70]);
        assert_eq!(run([160, 70, 65, 255]), [160, 70, 65, 255]);
        pair.reset();
        let mut p = [154, 68, 60, 255];
        pair.blend(&mut p, HIGH);
        assert_eq!(p, [154, 68, 60, 255]);
        pair.blend(&mut p, LOW);
        assert!(pair.last.is_empty());
    }

    #[test]
    fn flat_fields_lose_more_chroma_than_luma_noise() {
        let mut seed = 42u32;
        let mut sample = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            64 + (seed >> 28) as u8
        };
        let input: Vec<_> = (0..64 * 48)
            .flat_map(|_| [sample(), sample(), sample(), 255])
            .collect();
        let residual = |gain: Option<Exposure>| {
            let mut pixels = input.clone();
            if let Some(e) = gain {
                Filter::default().apply::<4>(&mut pixels, 64, e);
            }
            let mut energy = [0i64; 2];
            for pixel in pixels.chunks_exact(4) {
                assert_eq!(pixel[3], 255);
                let [r, g, b] = [pixel[0], pixel[1], pixel[2]].map(i64::from);
                energy[0] += (r + 2 * g + b - 286).pow(2);
                energy[1] += (r - g).pow(2) + (b - g).pow(2);
            }
            energy
        };
        let before = residual(None);
        let low = residual(Some(LOW));
        let high = residual(Some(HIGH));
        assert!(high[0] * 2 < before[0] && high[1] * 3 < before[1]);
        assert!(high[1] < low[1] && low[1] < before[1]);
    }

    #[test]
    fn preserves_thin_colour_lines_in_preview() {
        let mut pixels: Vec<u8> = (0..32 * 16)
            .flat_map(|i| {
                if i % 32 == 16 {
                    [12, 25, 238, 255]
                } else {
                    [75, 75, 75, 255]
                }
            })
            .collect();
        let original = pixels.clone();
        Filter::default().apply::<4>(&mut pixels, 32, HIGH);
        assert_eq!(pixels, original);
    }

    #[test]
    fn preserves_colour_and_luminance_edges_and_short_rows() {
        let mut filter = Filter::default();
        for width in [1, 2, 15, 32] {
            for colour in [[230, 230, 230], [152, 22, 2]] {
                let mut pixels: Vec<u8> = (0..width * 7)
                    .flat_map(|i| {
                        if i % width < width / 2 {
                            [50; 3]
                        } else {
                            colour
                        }
                    })
                    .collect();
                let original = pixels.clone();
                filter.apply::<3>(&mut pixels, width, HIGH);
                assert_eq!(pixels, original);
            }
        }
    }
}
