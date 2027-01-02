//! Uncompressed Adobe DNG 1.4 writer for raw 10-bit Bayer sensor frames.
//!
//! Unpacks either Qualcomm CAMSS packed MIPI RAW10 or MediaTek SENINF shifted
//! 16-bit samples into 16-bit little-endian CFA values (`0..=1023`) and emits a
//! standard single-strip TIFF/DNG container with color calibration, white
//! balance, and EXIF metadata.

use std::io::{self, Write};

use crate::camera::{Bayer, Camera, Pipeline};
use crate::exif::{
    ExifMetadata, Ifd, TAG_DATETIME, TAG_EXIF_IFD, TAG_GPS_IFD, TAG_MAKE, TAG_MODEL,
    TAG_ORIENTATION, TAG_SOFTWARE, build_exif_ifd, build_gps_ifd, format_exif_datetime,
    reduce_rational, write_tiff_header,
};
use crate::isp::{Exposure, Rendering};

// Standard TIFF / TIFF-EP / DNG 1.4 tags.
const TAG_NEW_SUBFILE_TYPE: u16 = 0x00FE;
const TAG_IMAGE_WIDTH: u16 = 0x0100;
const TAG_IMAGE_LENGTH: u16 = 0x0101;
const TAG_BITS_PER_SAMPLE: u16 = 0x0102;
const TAG_COMPRESSION: u16 = 0x0103;
const TAG_PHOTOMETRIC_INTERPRETATION: u16 = 0x0106;
const TAG_STRIP_OFFSETS: u16 = 0x0111;
const TAG_SAMPLES_PER_PIXEL: u16 = 0x0115;
const TAG_ROWS_PER_STRIP: u16 = 0x0116;
const TAG_STRIP_BYTE_COUNTS: u16 = 0x0117;
const TAG_PLANAR_CONFIGURATION: u16 = 0x011C;
const TAG_CFA_REPEAT_PATTERN_DIM: u16 = 0x828D;
const TAG_CFA_PATTERN: u16 = 0x828E;
const TAG_DNG_VERSION: u16 = 0xC612;
const TAG_DNG_BACKWARD_VERSION: u16 = 0xC613;
const TAG_UNIQUE_CAMERA_MODEL: u16 = 0xC614;
const TAG_CFA_PLANE_COLOR: u16 = 0xC616;
const TAG_CFA_LAYOUT: u16 = 0xC617;
const TAG_BLACK_LEVEL_REPEAT_DIM: u16 = 0xC619;
const TAG_BLACK_LEVEL: u16 = 0xC61A;
const TAG_WHITE_LEVEL: u16 = 0xC61D;
const TAG_COLOR_MATRIX_1: u16 = 0xC621;
const TAG_AS_SHOT_NEUTRAL: u16 = 0xC628;
const TAG_CALIBRATION_ILLUMINANT_1: u16 = 0xC65A;

const PHOTOMETRIC_CFA: u16 = 32803;
const ILLUMINANT_D65: u16 = 21;

/// IEC 61966-2-1 linear sRGB to CIE XYZ (D65), row-major.
const XYZ_FROM_SRGB: [f64; 9] = [
    0.412_456_4,
    0.357_576_1,
    0.180_437_5,
    0.212_672_9,
    0.715_152_2,
    0.072_175_0,
    0.019_333_9,
    0.119_192_0,
    0.950_304_1,
];

/// Fallback CIE XYZ (D65) to linear sRGB matrix, row-major.
const XYZ_TO_SRGB: [f64; 9] = [
    3.240_454_2,
    -1.537_138_5,
    -0.498_531_4,
    -0.969_266_0,
    1.876_010_8,
    0.041_556_0,
    0.055_643_4,
    -0.204_025_9,
    1.057_225_2,
];

fn orientation_for_rotation(rotation: u32) -> u16 {
    match rotation % 360 {
        90 => 6,
        180 => 3,
        270 => 8,
        _ => 1,
    }
}

fn cfa_pattern(bayer: Bayer) -> [u8; 4] {
    match bayer {
        Bayer::Rggb => [0, 1, 1, 2],
        Bayer::Grbg => [1, 0, 2, 1],
        Bayer::Gbrg => [1, 2, 0, 1],
        Bayer::Bggr => [2, 1, 1, 0],
    }
}

fn mat3_mul(a: [f64; 9], b: [f64; 9]) -> [f64; 9] {
    let mut out = [0.0; 9];
    for row in 0..3 {
        for col in 0..3 {
            out[row * 3 + col] =
                a[row * 3] * b[col] + a[row * 3 + 1] * b[3 + col] + a[row * 3 + 2] * b[6 + col];
        }
    }
    out
}

fn mat3_inv(m: [f64; 9]) -> Option<[f64; 9]> {
    let c00 = m[4] * m[8] - m[5] * m[7];
    let c01 = -(m[3] * m[8] - m[5] * m[6]);
    let c02 = m[3] * m[7] - m[4] * m[6];
    let c10 = -(m[1] * m[8] - m[2] * m[7]);
    let c11 = m[0] * m[8] - m[2] * m[6];
    let c12 = -(m[0] * m[7] - m[1] * m[6]);
    let c20 = m[1] * m[5] - m[2] * m[4];
    let c21 = -(m[0] * m[5] - m[2] * m[3]);
    let c22 = m[0] * m[4] - m[1] * m[3];

    let det = m[0] * c00 + m[1] * c01 + m[2] * c02;
    if !det.is_finite() || det.abs() < 1e-6 {
        return None;
    }
    let inv_det = 1.0 / det;
    let inv = [
        c00 * inv_det,
        c10 * inv_det,
        c20 * inv_det,
        c01 * inv_det,
        c11 * inv_det,
        c21 * inv_det,
        c02 * inv_det,
        c12 * inv_det,
        c22 * inv_det,
    ];
    if inv.iter().all(|v| v.is_finite() && v.abs() < 100.0) {
        Some(inv)
    } else {
        None
    }
}

/// Computes DNG `ColorMatrix1` (CIE XYZ D65 to camera raw space) as 9 SRATIONALs
/// by inverting `XYZ_from_sRGB * rendering.ccm`, falling back to `XYZ_to_sRGB`
/// when `ccm` is non-finite or singular.
fn color_matrix_1(ccm: [f32; 9]) -> [(i32, i32); 9] {
    let xyz_to_cam = if ccm.iter().all(|v| v.is_finite()) {
        let ccm_f64 = ccm.map(|v| v as f64);
        let cam_to_xyz = mat3_mul(XYZ_FROM_SRGB, ccm_f64);
        mat3_inv(cam_to_xyz).unwrap_or(XYZ_TO_SRGB)
    } else {
        XYZ_TO_SRGB
    };
    xyz_to_cam.map(|v| ((v * 10_000.0).round() as i32, 10_000))
}

/// Computes DNG `AsShotNeutral` (`[1/wb[0], 1/wb[1], 1/wb[2]]` normalized so
/// green is 1.0) as 3 RATIONALs.
fn as_shot_neutral(wb: [f32; 3]) -> [(u32, u32); 3] {
    let clean = wb.map(|g| {
        if g.is_finite() && g > 0.0 {
            g as f64
        } else {
            1.0
        }
    });
    let inv = [1.0 / clean[0], 1.0 / clean[1], 1.0 / clean[2]];
    let norm = [inv[0] / inv[1], 1.0, inv[2] / inv[1]];
    norm.map(|v| {
        let num = (v.clamp(1e-4, 100.0) * 10_000.0).round() as u32;
        reduce_rational(num.max(1), 10_000)
    })
}

/// Writes an uncompressed Adobe DNG 1.4 file for a raw 10-bit Bayer sensor
/// frame to `out`.
pub fn write_dng(
    raw: &[u8],
    stride: usize,
    camera: &Camera,
    exposure: Exposure,
    rendering: &Rendering,
    meta: &ExifMetadata,
    out: &mut impl Write,
) -> io::Result<()> {
    let width = camera.width as usize;
    let height = camera.height as usize;
    if width == 0 || height == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "DNG image dimensions must be non-zero",
        ));
    }
    let min_row_bytes = match camera.pipeline {
        Pipeline::QcomCamss | Pipeline::Csis => width.div_ceil(4) * 5,
        Pipeline::MtkSeninf { .. } => width * 2,
    };
    if stride < min_row_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("row stride {stride} smaller than minimum {min_row_bytes}"),
        ));
    }
    let required_raw = height
        .checked_mul(stride)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "raw frame size overflow"))?;
    if raw.len() < required_raw {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "raw frame truncated: got {} bytes, need {required_raw}",
                raw.len()
            ),
        ));
    }

    let strip_byte_counts = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(2))
        .and_then(|bytes| u32::try_from(bytes).ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "DNG strip size overflow"))?;

    // Build an EXIF view aligned with the raw sensor frame, falling back to
    // `exposure` when `meta` leaves shutter or ISO unset.
    let mut dng_meta = meta.clone();
    dng_meta.width = camera.width;
    dng_meta.height = camera.height;
    if !(dng_meta.exposure_us.is_finite() && dng_meta.exposure_us > 0.0) {
        dng_meta.exposure_us = exposure.lines as f32 * camera.line_us;
    }
    if dng_meta.iso == 0 {
        dng_meta.iso = (exposure.gain * exposure.digital * 100.0)
            .round()
            .clamp(1.0, 65535.0) as u32;
    }

    let datetime = dng_meta.timestamp_secs.and_then(format_exif_datetime);
    let mut exif_ifd = build_exif_ifd(&dng_meta, datetime.as_deref());
    let mut gps_ifd = build_gps_ifd(&dng_meta);

    let model = if !dng_meta.model.is_empty() {
        dng_meta.model.as_str()
    } else if !camera.name.is_empty() {
        camera.name.as_str()
    } else {
        "braun"
    };
    let software = if !dng_meta.software.is_empty() {
        dng_meta.software.as_str()
    } else {
        "braun"
    };
    let unique_model = if !dng_meta.make.is_empty() && !dng_meta.model.is_empty() {
        format!("{} {}", dng_meta.make, dng_meta.model)
    } else {
        model.to_string()
    };

    let black_scaled = (camera.black.max(0.0) * 100.0).round() as u32;
    let (black_num, black_den) = reduce_rational(black_scaled, 100);
    let white_level = camera.clip.round().clamp(1.0, 1023.0) as u32;
    let cm1 = color_matrix_1(rendering.ccm);
    let neutral = as_shot_neutral(rendering.wb);

    let mut ifd0 = Ifd::new();
    ifd0.push_long(TAG_NEW_SUBFILE_TYPE, 0);
    ifd0.push_long(TAG_IMAGE_WIDTH, camera.width);
    ifd0.push_long(TAG_IMAGE_LENGTH, camera.height);
    ifd0.push_short(TAG_BITS_PER_SAMPLE, 16);
    ifd0.push_short(TAG_COMPRESSION, 1);
    ifd0.push_short(TAG_PHOTOMETRIC_INTERPRETATION, PHOTOMETRIC_CFA);
    if !dng_meta.make.is_empty() {
        ifd0.push_ascii(TAG_MAKE, &dng_meta.make);
    }
    ifd0.push_ascii(TAG_MODEL, model);
    ifd0.push_long(TAG_STRIP_OFFSETS, 0);
    ifd0.push_short(TAG_ORIENTATION, orientation_for_rotation(camera.rotation));
    ifd0.push_short(TAG_SAMPLES_PER_PIXEL, 1);
    ifd0.push_long(TAG_ROWS_PER_STRIP, camera.height);
    ifd0.push_long(TAG_STRIP_BYTE_COUNTS, strip_byte_counts);
    ifd0.push_short(TAG_PLANAR_CONFIGURATION, 1);
    ifd0.push_ascii(TAG_SOFTWARE, software);
    if let Some(dt) = datetime.as_deref() {
        ifd0.push_ascii(TAG_DATETIME, dt);
    }
    ifd0.push_shorts(TAG_CFA_REPEAT_PATTERN_DIM, &[2, 2]);
    ifd0.push_bytes(TAG_CFA_PATTERN, &cfa_pattern(camera.bayer));
    ifd0.push_long(TAG_EXIF_IFD, 0);
    if gps_ifd.is_some() {
        ifd0.push_long(TAG_GPS_IFD, 0);
    }
    ifd0.push_bytes(TAG_DNG_VERSION, &[1, 4, 0, 0]);
    ifd0.push_bytes(TAG_DNG_BACKWARD_VERSION, &[1, 4, 0, 0]);
    ifd0.push_ascii(TAG_UNIQUE_CAMERA_MODEL, &unique_model);
    ifd0.push_bytes(TAG_CFA_PLANE_COLOR, &[0, 1, 2]);
    ifd0.push_short(TAG_CFA_LAYOUT, 1);
    ifd0.push_shorts(TAG_BLACK_LEVEL_REPEAT_DIM, &[1, 1]);
    ifd0.push_rational(TAG_BLACK_LEVEL, black_num, black_den);
    ifd0.push_long(TAG_WHITE_LEVEL, white_level);
    ifd0.push_srationals(TAG_COLOR_MATRIX_1, &cm1);
    ifd0.push_rationals(TAG_AS_SHOT_NEUTRAL, &neutral);
    ifd0.push_short(TAG_CALIBRATION_ILLUMINANT_1, ILLUMINANT_D65);

    let ifd0_offset: u32 = 8;
    let exif_offset: u32 = ifd0_offset + ifd0.serialized_len() as u32;
    ifd0.set_long(TAG_EXIF_IFD, exif_offset);

    let gps_offset: u32 = exif_offset + exif_ifd.serialized_len() as u32;
    let strip_offset: u32 = if gps_ifd.is_some() {
        ifd0.set_long(TAG_GPS_IFD, gps_offset);
        gps_offset + gps_ifd.as_ref().map_or(0, Ifd::serialized_len) as u32
    } else {
        gps_offset
    };
    ifd0.set_long(TAG_STRIP_OFFSETS, strip_offset);

    let mut header = Vec::with_capacity(strip_offset as usize);
    write_tiff_header(&mut header);
    ifd0.write_into(ifd0_offset, &mut header);
    exif_ifd.write_into(exif_offset, &mut header);
    if let Some(gps) = gps_ifd.as_mut() {
        gps.write_into(gps_offset, &mut header);
    }
    debug_assert_eq!(header.len(), strip_offset as usize);
    out.write_all(&header)?;

    let mut row_buf = vec![0u8; width * 2];
    for y in 0..height {
        let src_row = &raw[y * stride..][..stride];
        for x in 0..width {
            let sample = camera.sample(src_row, x).round().clamp(0.0, 1023.0) as u16;
            let bytes = sample.to_le_bytes();
            row_buf[2 * x] = bytes[0];
            row_buf[2 * x + 1] = bytes[1];
        }
        out.write_all(&row_buf)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use crate::camera::{Bayer, Camera, Colour, Facing, Pipeline};
    use crate::exif::{
        ExifMetadata, GpsData, TYPE_ASCII, TYPE_BYTE, TYPE_LONG, TYPE_RATIONAL, TYPE_SHORT,
        TYPE_SRATIONAL, TYPE_UNDEFINED,
    };
    use crate::isp::{Exposure, Rendering};

    use super::*;

    fn test_camera(pipeline: Pipeline, bayer: Bayer, rotation: u32, w: u32, h: u32) -> Camera {
        Camera {
            id: "test-cam".into(),
            model: "imx890".into(),
            name: "IMX890".into(),
            entity: "imx890 1-001a".into(),
            media: PathBuf::from("/dev/media0"),
            phy: "msm_csiphy0".into(),
            pipeline,
            facing: Facing::Back,
            role: None,
            zoom: Some(1.0),
            width: w,
            height: h,
            bayer,
            black: 64.0,
            clip: 1000.0,
            line_us: 10.0,
            min_lines: 4,
            max_lines: 4000,
            line_step: 1,
            gain: None,
            gain_codes: 0..=1024,
            max_gain: 16.0,
            rotation,
            mirror: false,
            lens: None,
            ois: None,
            colour: Colour::untuned(),
            tuned: false,
            notes: Vec::new(),
        }
    }

    fn pack_raw10(pixels: &[u16], width: usize, height: usize, stride: usize) -> Vec<u8> {
        let mut buf = vec![0u8; height * stride];
        for y in 0..height {
            let row = &mut buf[y * stride..][..stride];
            for group in 0..width.div_ceil(4) {
                let mut low = 0u8;
                for sub in 0..4 {
                    let x = group * 4 + sub;
                    let sample = if x < width {
                        pixels[y * width + x] & 0x3FF
                    } else {
                        0
                    };
                    row[group * 5 + sub] = (sample >> 2) as u8;
                    low |= ((sample & 3) as u8) << (2 * sub);
                }
                row[group * 5 + 4] = low;
            }
        }
        buf
    }

    fn pack_mtk16(pixels: &[u16], width: usize, height: usize, stride: usize) -> Vec<u8> {
        let mut buf = vec![0u8; height * stride];
        for y in 0..height {
            let row = &mut buf[y * stride..][..stride];
            for x in 0..width {
                let shifted = (pixels[y * width + x] & 0x3FF) << 4;
                let bytes = shifted.to_le_bytes();
                row[2 * x] = bytes[0];
                row[2 * x + 1] = bytes[1];
            }
        }
        buf
    }

    #[derive(Debug)]
    struct Entry {
        field_type: u16,
        count: u32,
        bytes: Vec<u8>,
    }

    fn parse_ifd(tiff: &[u8], offset: usize) -> BTreeMap<u16, Entry> {
        let count = u16::from_le_bytes([tiff[offset], tiff[offset + 1]]) as usize;
        let mut cursor = offset + 2;
        let mut prev_tag = None;
        let mut map = BTreeMap::new();
        for _ in 0..count {
            let tag = u16::from_le_bytes([tiff[cursor], tiff[cursor + 1]]);
            if let Some(prev) = prev_tag {
                assert!(
                    prev < tag,
                    "IFD tags not strictly ascending: 0x{prev:04X} >= 0x{tag:04X}"
                );
            }
            prev_tag = Some(tag);
            let field_type = u16::from_le_bytes([tiff[cursor + 2], tiff[cursor + 3]]);
            let val_count = u32::from_le_bytes([
                tiff[cursor + 4],
                tiff[cursor + 5],
                tiff[cursor + 6],
                tiff[cursor + 7],
            ]);
            let unit = match field_type {
                TYPE_BYTE | TYPE_ASCII | TYPE_UNDEFINED => 1,
                TYPE_SHORT => 2,
                TYPE_LONG => 4,
                TYPE_RATIONAL | TYPE_SRATIONAL => 8,
                other => panic!("unexpected TIFF type {other}"),
            };
            let len = val_count as usize * unit;
            let bytes = if len <= 4 {
                tiff[cursor + 8..cursor + 8 + len].to_vec()
            } else {
                let off = u32::from_le_bytes([
                    tiff[cursor + 8],
                    tiff[cursor + 9],
                    tiff[cursor + 10],
                    tiff[cursor + 11],
                ]) as usize;
                assert_eq!(off % 2, 0, "TIFF out-of-line offset must be even");
                tiff[off..off + len].to_vec()
            };
            map.insert(
                tag,
                Entry {
                    field_type,
                    count: val_count,
                    bytes,
                },
            );
            cursor += 12;
        }
        let next = u32::from_le_bytes([
            tiff[cursor],
            tiff[cursor + 1],
            tiff[cursor + 2],
            tiff[cursor + 3],
        ]);
        assert_eq!(next, 0);
        map
    }

    fn u16_val(entry: &Entry) -> u16 {
        assert_eq!(entry.field_type, TYPE_SHORT);
        assert_eq!(entry.count, 1);
        u16::from_le_bytes([entry.bytes[0], entry.bytes[1]])
    }

    fn u32_val(entry: &Entry) -> u32 {
        assert_eq!(entry.field_type, TYPE_LONG);
        assert_eq!(entry.count, 1);
        u32::from_le_bytes([
            entry.bytes[0],
            entry.bytes[1],
            entry.bytes[2],
            entry.bytes[3],
        ])
    }

    fn ascii_val(entry: &Entry) -> String {
        assert_eq!(entry.field_type, TYPE_ASCII);
        assert_eq!(*entry.bytes.last().unwrap(), 0);
        String::from_utf8(entry.bytes[..entry.bytes.len() - 1].to_vec()).unwrap()
    }

    #[test]
    fn write_dng_qcom_camss_unpacks_and_validates_tags() {
        let (w, h) = (8usize, 6usize);
        let stride = 16; // wider than minimum 10 bytes
        let pixels: Vec<u16> = (0..w * h).map(|i| ((i * 23 + 7) % 1024) as u16).collect();
        let raw = pack_raw10(&pixels, w, h, stride);
        let camera = test_camera(Pipeline::QcomCamss, Bayer::Rggb, 90, w as u32, h as u32);
        let exposure = Exposure {
            lines: 1000,
            gain: 2.0,
            digital: 1.0,
        };
        let rendering = Rendering::neutral(&camera.colour);
        let meta = ExifMetadata {
            make: "OnePlus".into(),
            model: "12R".into(),
            software: "Denial Camera (braun)".into(),
            timestamp_secs: Some(1_700_000_000),
            exposure_us: 10_000.0,
            iso: 200,
            wb_auto: true,
            digital_zoom: 1.0,
            gps: Some(GpsData {
                latitude: 48.8566,
                longitude: 2.3522,
                altitude: Some(35.0),
                timestamp: 1_700_000_000,
            }),
            ..Default::default()
        };

        let mut file = Vec::new();
        write_dng(
            &raw, stride, &camera, exposure, &rendering, &meta, &mut file,
        )
        .unwrap();

        // TIFF header.
        assert_eq!(&file[0..2], b"II");
        assert_eq!(u16::from_le_bytes([file[2], file[3]]), 42);
        let ifd0_off = u32::from_le_bytes([file[4], file[5], file[6], file[7]]) as usize;
        assert_eq!(ifd0_off, 8);

        let ifd0 = parse_ifd(&file, ifd0_off);
        assert_eq!(u32_val(&ifd0[&TAG_NEW_SUBFILE_TYPE]), 0);
        assert_eq!(u32_val(&ifd0[&TAG_IMAGE_WIDTH]), w as u32);
        assert_eq!(u32_val(&ifd0[&TAG_IMAGE_LENGTH]), h as u32);
        assert_eq!(u16_val(&ifd0[&TAG_BITS_PER_SAMPLE]), 16);
        assert_eq!(u16_val(&ifd0[&TAG_COMPRESSION]), 1);
        assert_eq!(
            u16_val(&ifd0[&TAG_PHOTOMETRIC_INTERPRETATION]),
            PHOTOMETRIC_CFA
        );
        assert_eq!(ascii_val(&ifd0[&TAG_MAKE]), "OnePlus");
        assert_eq!(ascii_val(&ifd0[&TAG_MODEL]), "12R");
        assert_eq!(ascii_val(&ifd0[&TAG_SOFTWARE]), "Denial Camera (braun)");
        assert_eq!(ascii_val(&ifd0[&TAG_UNIQUE_CAMERA_MODEL]), "OnePlus 12R");
        assert_eq!(u16_val(&ifd0[&TAG_ORIENTATION]), 6);
        assert_eq!(u16_val(&ifd0[&TAG_SAMPLES_PER_PIXEL]), 1);
        assert_eq!(u32_val(&ifd0[&TAG_ROWS_PER_STRIP]), h as u32);
        assert_eq!(u16_val(&ifd0[&TAG_PLANAR_CONFIGURATION]), 1);
        assert_eq!(ifd0[&TAG_CFA_PATTERN].bytes, vec![0, 1, 1, 2]);
        assert_eq!(ifd0[&TAG_DNG_VERSION].bytes, vec![1, 4, 0, 0]);
        assert_eq!(ifd0[&TAG_DNG_BACKWARD_VERSION].bytes, vec![1, 4, 0, 0]);
        assert_eq!(ifd0[&TAG_CFA_PLANE_COLOR].bytes, vec![0, 1, 2]);
        assert_eq!(u16_val(&ifd0[&TAG_CFA_LAYOUT]), 1);
        assert_eq!(u32_val(&ifd0[&TAG_WHITE_LEVEL]), 1000);
        assert_eq!(
            u16_val(&ifd0[&TAG_CALIBRATION_ILLUMINANT_1]),
            ILLUMINANT_D65
        );

        let black = &ifd0[&TAG_BLACK_LEVEL].bytes;
        assert_eq!(
            u32::from_le_bytes([black[0], black[1], black[2], black[3]]),
            64
        );
        assert_eq!(
            u32::from_le_bytes([black[4], black[5], black[6], black[7]]),
            1
        );

        // Verify AsShotNeutral matches [1/2.0, 1/1.0, 1/1.6].
        let neutral_bytes = &ifd0[&TAG_AS_SHOT_NEUTRAL].bytes;
        let neutral: Vec<f64> = neutral_bytes
            .chunks_exact(8)
            .map(|c| {
                u32::from_le_bytes([c[0], c[1], c[2], c[3]]) as f64
                    / u32::from_le_bytes([c[4], c[5], c[6], c[7]]) as f64
            })
            .collect();
        assert!((neutral[0] - 0.5).abs() < 1e-4);
        assert!((neutral[1] - 1.0).abs() < 1e-4);
        assert!((neutral[2] - 0.625).abs() < 1e-4);

        // Verify ExifIFD and GPSIFD are valid and sorted.
        let exif_off = u32_val(&ifd0[&TAG_EXIF_IFD]) as usize;
        let exif = parse_ifd(&file, exif_off);
        assert_eq!(u32_val(&exif[&0xA002]), w as u32);
        assert_eq!(u32_val(&exif[&0xA003]), h as u32);
        let gps_off = u32_val(&ifd0[&TAG_GPS_IFD]) as usize;
        let _gps = parse_ifd(&file, gps_off);

        // Verify strip placement and pixel-exact unpacking.
        let strip_off = u32_val(&ifd0[&TAG_STRIP_OFFSETS]) as usize;
        let strip_bytes = u32_val(&ifd0[&TAG_STRIP_BYTE_COUNTS]) as usize;
        assert_eq!(strip_bytes, w * h * 2);
        assert_eq!(strip_off + strip_bytes, file.len());

        let unpacked: Vec<u16> = file[strip_off..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert_eq!(unpacked, pixels);
    }

    #[test]
    fn write_dng_mtk_seninf_and_all_bayer_patterns_and_orientations() {
        let cases = [
            (Bayer::Rggb, [0u8, 1, 1, 2], 0u32, 1u16),
            (Bayer::Grbg, [1u8, 0, 2, 1], 90u32, 6u16),
            (Bayer::Gbrg, [1u8, 2, 0, 1], 180u32, 3u16),
            (Bayer::Bggr, [2u8, 1, 1, 0], 270u32, 8u16),
        ];
        let (w, h) = (6usize, 4usize);
        let stride = 16;
        let pixels: Vec<u16> = (0..w * h).map(|i| ((i * 41 + 3) % 1024) as u16).collect();
        let raw = pack_mtk16(&pixels, w, h, stride);
        let exposure = Exposure {
            lines: 500,
            gain: 4.0,
            digital: 1.5,
        };

        for (bayer, expected_cfa, rotation, expected_orient) in cases {
            let camera = test_camera(
                Pipeline::MtkSeninf {
                    camsv: "camsv0".into(),
                    video: "video0".into(),
                },
                bayer,
                rotation,
                w as u32,
                h as u32,
            );
            let rendering = Rendering::neutral(&camera.colour);
            let mut file = Vec::new();
            write_dng(
                &raw,
                stride,
                &camera,
                exposure,
                &rendering,
                &ExifMetadata::default(),
                &mut file,
            )
            .unwrap();

            let ifd0 = parse_ifd(&file, 8);
            assert_eq!(ifd0[&TAG_CFA_PATTERN].bytes, expected_cfa);
            assert_eq!(u16_val(&ifd0[&TAG_ORIENTATION]), expected_orient);
            assert_eq!(ascii_val(&ifd0[&TAG_MODEL]), "IMX890");
            assert_eq!(ascii_val(&ifd0[&TAG_UNIQUE_CAMERA_MODEL]), "IMX890");

            // Default metadata falls back to Exposure (500 * 10 us = 5 ms, ISO = 4 * 1.5 * 100 = 600).
            let exif_off = u32_val(&ifd0[&TAG_EXIF_IFD]) as usize;
            let exif = parse_ifd(&file, exif_off);
            let exp_bytes = &exif[&0x829A].bytes;
            assert_eq!(
                (
                    u32::from_le_bytes([exp_bytes[0], exp_bytes[1], exp_bytes[2], exp_bytes[3]]),
                    u32::from_le_bytes([exp_bytes[4], exp_bytes[5], exp_bytes[6], exp_bytes[7]]),
                ),
                (1, 200)
            );
            assert_eq!(u16_val(&exif[&0x8827]), 600);

            let strip_off = u32_val(&ifd0[&TAG_STRIP_OFFSETS]) as usize;
            let strip_bytes = u32_val(&ifd0[&TAG_STRIP_BYTE_COUNTS]) as usize;
            assert_eq!(strip_off + strip_bytes, file.len());

            let unpacked: Vec<u16> = file[strip_off..]
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            assert_eq!(unpacked, pixels);
        }
    }

    #[test]
    fn color_matrix_inverts_valid_ccm_and_falls_back_when_singular() {
        let identity = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
        let cm = color_matrix_1(identity);
        for (got, expected) in cm.iter().zip(XYZ_TO_SRGB.iter()) {
            let val = got.0 as f64 / got.1 as f64;
            assert!(
                (val - expected).abs() < 2e-4,
                "got={val} expected={expected}"
            );
        }

        let singular = [0.0; 9];
        let fallback = color_matrix_1(singular);
        for (got, expected) in fallback.iter().zip(XYZ_TO_SRGB.iter()) {
            let val = got.0 as f64 / got.1 as f64;
            assert!((val - expected).abs() < 2e-4);
        }

        // Realistic non-diagonal CCM: (XYZ_FROM_SRGB * ccm) * ColorMatrix1 ~= I.
        let ccm = [1.45f32, -0.35, -0.10, -0.15, 1.30, -0.15, 0.05, -0.35, 1.30];
        let cm = color_matrix_1(ccm);
        let cm_f64 = cm.map(|(n, d)| n as f64 / d as f64);
        let prod = mat3_mul(mat3_mul(XYZ_FROM_SRGB, ccm.map(|v| v as f64)), cm_f64);
        for row in 0..3 {
            for col in 0..3 {
                let target = if row == col { 1.0 } else { 0.0 };
                assert!(
                    (prod[row * 3 + col] - target).abs() < 1e-3,
                    "prod[{row},{col}] = {}",
                    prod[row * 3 + col]
                );
            }
        }
    }

    #[test]
    fn write_dng_rejects_short_buffer_or_stride() {
        let camera = test_camera(Pipeline::QcomCamss, Bayer::Rggb, 0, 8, 4);
        let exposure = Exposure {
            lines: 100,
            gain: 1.0,
            digital: 1.0,
        };
        let rendering = Rendering::neutral(&camera.colour);
        let mut out = Vec::new();
        assert!(
            write_dng(
                &[0u8; 40],
                8, // less than minimum 10 bytes for 8 pixels RAW10
                &camera,
                exposure,
                &rendering,
                &ExifMetadata::default(),
                &mut out,
            )
            .is_err()
        );
        assert!(
            write_dng(
                &[0u8; 20], // less than 4 * 10
                10,
                &camera,
                exposure,
                &rendering,
                &ExifMetadata::default(),
                &mut out,
            )
            .is_err()
        );
    }
}
