//! Synthetic QCOM MIPI RAW10 with nonzero row padding.
use crate::camera::{Bayer, Camera, Colour, Facing, Pipeline, Role};
use crate::isp::{self, Exposure, Rendering, Tone};
use crate::photo::{self, Group};

const W: usize = 64;
const H: usize = 48;
const STRIDE: usize = W * 5 / 4 + 16;

fn camera() -> Camera {
    Camera {
        id: String::new(),
        model: String::new(),
        name: String::new(),
        entity: String::new(),
        media: Default::default(),
        phy: String::new(),
        pipeline: Pipeline::QcomCamss,
        facing: Facing::Back,
        role: Some(Role::Auxiliary),
        zoom: None,
        width: W as u32,
        height: H as u32,
        bayer: Bayer::Mono,
        black: 64.0,
        clip: 1000.0,
        line_us: 26.0,
        min_lines: 4,
        max_lines: 1252,
        line_step: 1,
        gain: None,
        gain_codes: 0..=0,
        max_gain: 1.0,
        rotation: 0,
        mirror: false,
        lens: None,
        colour: Colour::untuned(),
        tuned: false,
        notes: vec![],
    }
}

fn frame(code: impl Fn(usize, usize) -> u16) -> Vec<u8> {
    let mut data = vec![0xad; STRIDE * H];
    for (y, row) in data.chunks_exact_mut(STRIDE).enumerate() {
        for x in (0..W).step_by(4) {
            let p = x / 4 * 5;
            row[p + 4] = 0;
            for i in 0..4 {
                let v = code(x + i, y);
                row[p + i] = (v >> 2) as u8;
                row[p + 4] |= ((v & 3) as u8) << (2 * i);
            }
        }
    }
    data
}

#[test]
fn packed_grey_uses_all_samples_and_no_colour_gains() {
    let mut c = camera();
    assert_eq!(c.bayer.mbus_code(), 0x200a);
    assert_eq!(c.bayer.fourcc().to_le_bytes(), *b"Y10P");
    assert_eq!(c.bayer.fourcc_u16(), None);
    let ramp = frame(|x, y| ((y * W + x) % 1024) as u16);
    for y in 0..H {
        for x in 0..W {
            assert_eq!(
                c.sample(&ramp[y * STRIDE..], x),
                ((y * W + x) % 1024) as f32
            );
        }
    }
    let scene = frame(|x, y| if x % 2 == 0 && y % 2 == 0 { 864 } else { 64 });
    let colour = Rendering::neutral(&c.colour);
    let tone = Tone::new();
    let light = 200.0 / 959.0;
    let grey = tone.display([light; 3])[0];
    for (rotation, w, h) in [(0, 32, 24), (90, 24, 32), (180, 32, 24), (270, 24, 32)] {
        c.rotation = rotation;
        let (img, stats) = isp::preview(&scene, STRIDE, &c, &colour, 1.0, 1.0, &tone);
        assert_eq!((img.width, img.height), (w, h));
        assert!(
            img.bgra
                .chunks_exact(4)
                .all(|p| p == [grey, grey, grey, 255])
        );
        assert!((stats.mean - light).abs() < 1e-5 && stats.high > 0.8);
    }
}

#[test]
fn monochrome_meter_keeps_exposure_control() {
    let c = camera();
    let current = Exposure::of(c.line_us * 400.0, &c);
    for (v, dark) in [(80, true), (980, false)] {
        let scene = frame(|_, _| v);
        let (_, stats) = isp::preview(
            &scene,
            STRIDE,
            &c,
            &Rendering::monochrome(),
            1.0,
            2.0,
            &Tone::new(),
        );
        let next = isp::meter(&stats, current, &c).unwrap();
        assert_eq!(next.total(&c) > current.total(&c), dark);
    }
}
#[test]
fn photo_rotates_full_resolution_luma_and_preserves_unclipped_neighbours() {
    let mut c = camera();
    c.rotation = 90;
    // A single bright sample per 2×2 cell must not turn the other three white.
    // The right half clips in the long exposure and is recovered from the short.
    let normal = frame(|x, y| {
        if x >= W / 2 || (x % 2 == 0 && y % 2 == 0) {
            1023
        } else {
            64
        }
    });
    let short = frame(|x, y| {
        if x >= W / 2 {
            200
        } else if x % 2 == 0 && y % 2 == 0 {
            1023
        } else {
            64
        }
    });
    let groups = [
        Group {
            exposure: 0.5,
            frames: vec![short],
        },
        Group {
            exposure: 1.0,
            frames: vec![normal],
        },
    ];
    let mut bytes = Vec::new();
    photo::develop(
        &groups,
        &c,
        STRIDE,
        1.0,
        1.0,
        1.0,
        None,
        &Rendering::neutral(&c.colour),
        &mut bytes,
    )
    .unwrap();
    let img = image::load_from_memory(&bytes).unwrap().into_rgb8();
    assert_eq!(img.dimensions(), (H as u32, W as u32));
    let wanted = Tone::new().display([272.0 / 959.0; 3])[0];
    for (x, y, pixel) in img.enumerate_pixels() {
        let [r, g, b] = pixel.0;
        assert_eq!((r, g), (g, b));
        if y >= W as u32 / 2 {
            assert!(
                r.abs_diff(wanted) < 5,
                "right half at {x},{y}: {r}, expected {wanted}"
            );
        } else if x % 2 == 1 && y % 2 == 0 {
            assert!(r > 235, "bright sample at {x},{y}: {r}");
        } else {
            assert!(r < 18, "dark neighbour at {x},{y}: {r}");
        }
    }
}
