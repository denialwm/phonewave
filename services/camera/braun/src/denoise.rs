//! Spatial noise reduction for a burst after tone mapping, before JPEG scaling.

use crate::isp::Exposure;

/// A cross of five RGB samples. Keep two original rows while writing in
/// place and leave a one-pixel border around the image.
pub(crate) fn photo(pixels: &mut [u8], width: usize, exposure: Exposure) {
    let stride = width * 3;
    if width < 3 || pixels.len() < stride * 3 {
        return;
    }
    let mut rows = vec![0; 2 * stride];
    let (mut above, mut row) = rows.split_at_mut(stride);
    above.copy_from_slice(&pixels[..stride]);
    let mut rest = &mut pixels[stride..];
    // The aligned burst is filtered at full resolution before JPEG scaling.
    let strength = 4 + 2 * stops(exposure);
    while rest.len() >= 2 * stride {
        let (dst, tail) = rest.split_at_mut(stride);
        row.copy_from_slice(dst);
        filter_row(above, row, &tail[..stride], dst, strength);
        std::mem::swap(&mut above, &mut row);
        rest = tail;
    }
}

fn stops(exposure: Exposure) -> i16 {
    (exposure.gain * exposure.digital)
        .log2()
        .clamp(0., 6.)
        .round() as i16
}

/// Zero keeps the preview shader on its original path. Score the
/// unfiltered preview during a sweep, even if the lens is still moving.
pub(crate) fn preview_strength(enabled: bool, focusing: bool, exposure: Exposure) -> f32 {
    if enabled && !focusing {
        // The preview averages each source block before tone mapping.
        // Keep a lighter correction after that reduction in sensor noise.
        f32::from((8 + 3 * stops(exposure) + 1) / 2)
    } else {
        0.
    }
}

fn filter_row(above: &[u8], row: &[u8], below: &[u8], dst: &mut [u8], strength: i16) {
    let width = row.len() / 3;
    let above = above.as_chunks::<3>().0;
    let below = below.as_chunks::<3>().0;
    let row = row.as_chunks::<3>().0;
    let dst = dst.as_chunks_mut::<3>().0;
    assert!(above.len() == width && below.len() == width && dst.len() == width);
    for x in 1..width - 1 {
        let p = row[x];
        let mut range = 0u8;
        let mut delta = [0i16; 3];
        for c in 0..3 {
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
    fn skip_preview_filter_when_disabled_or_focusing() {
        assert_eq!(preview_strength(false, false, HIGH), 0.);
        assert_eq!(preview_strength(true, true, HIGH), 0.);
        assert_eq!(preview_strength(true, false, LOW), 4.);
        assert_eq!(preview_strength(true, false, HIGH), 12.);
    }

    #[test]
    fn preview_strength_is_lighter_after_cell_averaging() {
        for (stop, expected) in [4., 6., 7., 9., 10., 12., 13.].into_iter().enumerate() {
            let exposure = Exposure {
                gain: 2f32.powi(stop as i32),
                ..LOW
            };
            assert_eq!(preview_strength(true, false, exposure), expected);
        }
        assert_eq!(
            preview_strength(true, false, Exposure { gain: 256., ..LOW }),
            13.
        );
    }

    #[test]
    fn flat_fields_lose_more_chroma_than_luma_noise() {
        let mut seed = 42u32;
        let mut sample = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            64 + (seed >> 28) as u8
        };
        let input: Vec<_> = (0..64 * 48)
            .flat_map(|_| [sample(), sample(), sample()])
            .collect();
        let residual = |gain: Option<Exposure>| {
            let mut pixels = input.clone();
            if let Some(e) = gain {
                photo(&mut pixels, 64, e);
            }
            let mut energy = [0i64; 2];
            for pixel in pixels.chunks_exact(3) {
                let [r, g, b] = [pixel[0], pixel[1], pixel[2]].map(i64::from);
                energy[0] += (r + 2 * g + b - 286).pow(2);
                energy[1] += (r - g).pow(2) + (b - g).pow(2);
            }
            energy
        };
        let before = residual(None);
        let low = residual(Some(LOW));
        let high = residual(Some(HIGH));
        assert!(high[0] < low[0] && low[0] < before[0]);
        assert!(high[0] * 2 > before[0]);
        assert!(high[1] * 3 < before[1]);
        assert!(high[1] * before[0] < high[0] * before[1]);
        assert!(high[1] < low[1] && low[1] < before[1]);
    }

    #[test]
    fn preserves_thin_colour_lines() {
        let mut pixels: Vec<u8> = (0..32 * 16)
            .flat_map(|i| {
                if i % 32 == 16 {
                    [12, 25, 238]
                } else {
                    [75, 75, 75]
                }
            })
            .collect();
        let original = pixels.clone();
        photo(&mut pixels, 32, HIGH);
        assert_eq!(pixels, original);
    }

    #[test]
    fn preserves_colour_and_luminance_edges_and_short_rows() {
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
                photo(&mut pixels, width, HIGH);
                assert_eq!(pixels, original);
            }
        }
    }
}
