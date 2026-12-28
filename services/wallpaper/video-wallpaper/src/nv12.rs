//! One decoded frame in plain memory, and the upright RGB picture of it.

use std::io;

use crate::mp4::{Color, Matrix};
use crate::transform::Transform;

/// The visible part of an 8-bit 4:2:0 frame, its rows packed.
pub struct Nv12 {
    width: usize,
    height: usize,
    luma: Vec<u8>,
    /// Blue and red differences in turn, a pair for each two by two pixels.
    chroma: Vec<u8>,
    /// The size its colors are assumed by when nothing describes them.
    buffer: (u32, u32),
    color: Color,
}

/// An RGB picture, 8 bits a channel, its rows packed.
pub struct Rgb {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl Nv12 {
    /// Copies the `visible` rectangle (x, y, width, height) out of a frame's
    /// luma and chroma planes.
    pub fn copy(
        planes: [&[u8]; 2],
        strides: [usize; 2],
        visible: [u32; 4],
        color: Color,
    ) -> io::Result<Self> {
        let [x, y, width, height] = visible.map(|value| value as usize);
        let rows = |plane: &[u8], stride: usize, left: usize, top: usize, w: usize, h: usize| {
            let mut packed = Vec::with_capacity(w * h);
            for row in top..top + h {
                let start = row * stride + left;
                packed.extend_from_slice(plane.get(start..start + w)?);
            }
            Some(packed)
        };
        let copied = (width > 0 && height > 0).then(|| {
            Some((
                rows(planes[0], strides[0], x, y, width, height)?,
                rows(
                    planes[1],
                    strides[1],
                    x / 2 * 2,
                    y / 2,
                    width.div_ceil(2) * 2,
                    height.div_ceil(2),
                )?,
            ))
        });
        let (luma, chroma) = copied
            .flatten()
            .ok_or_else(|| io::Error::other("the picture is larger than its frame"))?;
        Ok(Self {
            width,
            height,
            luma,
            chroma,
            buffer: (visible[0] + visible[2], visible[1] + visible[3]),
            color,
        })
    }

    /// The same frame, its colors as `color` says.
    pub fn described(self, color: Color) -> Self {
        Self { color, ..self }
    }

    /// The picture turned upright, at most `longest` pixels long.
    pub fn upright(&self, transform: Transform, longest: Option<u32>) -> Rgb {
        let long = self.width.max(self.height);
        let to = longest.map_or(long, |longest| (longest.max(1) as usize).min(long));
        let scaled = |length: usize| ((length * to + long / 2) / long).max(1);
        let (width, height) = (scaled(self.width), scaled(self.height));
        let pixels = self.scaled(width, height);

        let size = (width as u32, height as u32);
        let (upright_width, upright_height) = transform.size(size);
        if transform == Transform::default() {
            return Rgb {
                width: upright_width,
                height: upright_height,
                pixels,
            };
        }
        let mut turned = Vec::with_capacity(pixels.len());
        for y in 0..upright_height {
            for x in 0..upright_width {
                let (x, y) = transform.source(x, y, size);
                let at = 3 * (y as usize * width + x as usize);
                turned.extend_from_slice(&pixels[at..at + 3]);
            }
        }
        Rgb {
            width: upright_width,
            height: upright_height,
            pixels: turned,
        }
    }

    /// The picture as it is stored, each pixel the mean of what it covers.
    fn scaled(&self, width: usize, height: usize) -> Vec<u8> {
        let columns = spans(self.width, width);
        let mut out = Vec::with_capacity(3 * width * height);
        let mut full = vec![[0f32; 3]; self.width];
        let mut row = vec![[0f32; 3]; width];
        let mut converted = None;
        for (top, weights) in spans(self.height, height) {
            let mut sum = vec![[0f32; 3]; width];
            for (y, weight) in (top..).zip(weights) {
                // Two rows of the result may share one of the frame's.
                if converted != Some(y) {
                    self.rgb_row(y, &mut full);
                    for (pixel, (left, weights)) in row.iter_mut().zip(&columns) {
                        *pixel = [0.0; 3];
                        for (source, weight) in full[*left..].iter().zip(weights) {
                            for channel in 0..3 {
                                pixel[channel] += source[channel] * weight;
                            }
                        }
                    }
                    converted = Some(y);
                }
                for (sum, pixel) in sum.iter_mut().zip(&row) {
                    for channel in 0..3 {
                        sum[channel] += pixel[channel] * weight;
                    }
                }
            }
            out.extend(sum.iter().flatten().map(|value| (value + 0.5) as u8));
        }
        out
    }

    /// Row `y` as RGB, 0 to 255. Chroma lies on every other pixel of a row,
    /// halfway between two rows, where H.264 and HEVC put it by default.
    fn rgb_row(&self, y: usize, out: &mut [[f32; 3]]) {
        let (matrix, full_range) = self.color.resolve(self.buffer);
        let (red, blue) = match matrix {
            Matrix::Bt601 => (0.299, 0.114),
            Matrix::Bt709 => (0.2126, 0.0722),
            Matrix::Bt2020 => (0.2627, 0.0593),
        };
        let green = 1.0 - red - blue;
        let (black, luma_scale, chroma_scale) = if full_range {
            (0.0, 1.0, 1.0)
        } else {
            (16.0, 255.0 / 219.0, 255.0 / 224.0)
        };
        let stride = self.width.div_ceil(2) * 2;
        let rows = self.height.div_ceil(2);
        let near = y / 2;
        let far = if y.is_multiple_of(2) {
            near.saturating_sub(1)
        } else {
            (near + 1).min(rows - 1)
        };
        let near = &self.chroma[near * stride..][..stride];
        let far = &self.chroma[far * stride..][..stride];
        let chroma = |pair: usize, part: usize| {
            let at = 2 * pair + part;
            f32::from(near[at]) * 0.75 + f32::from(far[at]) * 0.25
        };
        let luma = &self.luma[y * self.width..][..self.width];
        for (x, (pixel, luma)) in out.iter_mut().zip(luma).enumerate() {
            let difference = |part| {
                let left = chroma(x / 2, part);
                let value = if x % 2 == 0 {
                    left
                } else {
                    (left + chroma((x / 2 + 1).min(stride / 2 - 1), part)) / 2.0
                };
                (value - 128.0) * chroma_scale
            };
            let light = (f32::from(*luma) - black) * luma_scale;
            let r = light + 2.0 * (1.0 - red) * difference(1);
            let b = light + 2.0 * (1.0 - blue) * difference(0);
            let g = (light - red * r - blue * b) / green;
            *pixel = [r, g, b].map(|value| value.clamp(0.0, 255.0));
        }
    }
}

/// For each of `to` pixels, the first of `from` pixels it covers and how
/// much each counts.
fn spans(from: usize, to: usize) -> Vec<(usize, Vec<f32>)> {
    (0..to)
        .map(|index| {
            // In units of one `to`th of a source pixel.
            let (start, end) = (index * from, (index + 1) * from);
            let first = start / to;
            let weights = (first..end.div_ceil(to))
                .map(|pixel| {
                    let covered = end.min((pixel + 1) * to) - start.max(pixel * to);
                    covered as f32 / from as f32
                })
                .collect();
            (first, weights)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(luma: u8, chroma: [u8; 2], color: Color, size: [u32; 2]) -> Nv12 {
        let [width, height] = size.map(|value| value as usize);
        let chroma: Vec<u8> = chroma
            .into_iter()
            .cycle()
            .take(width * height.div_ceil(2))
            .collect();
        let luma = vec![luma; width * height];
        Nv12::copy(
            [&luma, &chroma],
            [width; 2],
            [0, 0, size[0], size[1]],
            color,
        )
        .unwrap()
    }

    #[test]
    fn colors_follow_the_matrix_and_the_range() {
        let pixel = |luma, chroma, color, size| {
            let rgb = flat(luma, chroma, color, size).upright(Transform::default(), Some(2));
            [rgb.pixels[0], rgb.pixels[1], rgb.pixels[2]]
        };
        let close = |a: [u8; 3], b: [u8; 3]| {
            assert!(
                a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 2),
                "{a:?} {b:?}"
            );
        };
        let none = Color::default();
        close(pixel(16, [128, 128], none, [4, 4]), [0, 0, 0]);
        close(pixel(235, [128, 128], none, [4, 4]), [255, 255, 255]);
        // Red, as BT.601 below HD and as BT.709 from there up.
        close(pixel(81, [90, 240], none, [4, 4]), [255, 0, 0]);
        close(pixel(63, [102, 240], none, [1280, 4]), [255, 0, 0]);
        // Unless the stream says otherwise.
        let full = Color {
            matrix: Some(Matrix::Bt601),
            full_range: Some(true),
        };
        close(pixel(76, [85, 255], full, [1280, 4]), [254, 0, 0]);
    }

    #[test]
    fn scales_to_the_longest_side_and_stands_upright() {
        // Dark on the left half, bright on the right, lying on its side.
        let mut luma = Vec::new();
        for _ in 0..40 {
            luma.extend([[16u8; 40], [235; 40]].concat());
        }
        let frame = Nv12::copy(
            [&luma, &[128; 80 * 20]],
            [80; 2],
            [0, 0, 80, 40],
            Color::default(),
        )
        .unwrap();
        let turned = Transform {
            turns: 1,
            mirrored: false,
        };
        let rgb = frame.upright(turned, Some(20));
        assert_eq!((rgb.width, rgb.height), (10, 20));
        // Turned clockwise, the left half is on top.
        assert!(rgb.pixels[..3 * 10 * 10].iter().all(|value| *value == 0));
        assert!(rgb.pixels[3 * 10 * 10..].iter().all(|value| *value == 255));
        assert_eq!(frame.upright(turned, Some(900)).height, 80);
        assert_eq!(frame.upright(turned, None).width, 40);
    }

    #[test]
    fn spans_share_out_every_pixel() {
        for (from, to) in [(7, 3), (1080, 607), (5, 5), (9, 1)] {
            let mut covered = vec![0f32; from];
            for (first, weights) in spans(from, to) {
                assert!((weights.iter().sum::<f32>() - 1.0).abs() < 1e-4);
                for (pixel, weight) in covered[first..].iter_mut().zip(weights) {
                    *pixel += weight * from as f32 / to as f32;
                }
            }
            assert!(covered.iter().all(|sum| (sum - 1.0).abs() < 1e-3));
        }
    }

    #[test]
    fn a_picture_past_its_frame_is_refused() {
        let color = Color::default();
        assert!(Nv12::copy([&[0; 16], &[0; 8]], [4; 2], [0, 0, 4, 5], color).is_err());
        assert!(Nv12::copy([&[0; 16], &[0; 7]], [4; 2], [0, 0, 4, 4], color).is_err());
        assert!(Nv12::copy([&[0; 16], &[0; 8]], [4; 2], [0, 0, 0, 4], color).is_err());
    }
}
