//! Pure-Rust EXIF 2.32 metadata writer and JPEG APP1 injector.
//!
//! Builds a little-endian TIFF container (`II`, 42) with IFD0, ExifIFD, and an
//! optional GPSInfoIFD. All directory entries are emitted in strictly ascending
//! tag order with word-aligned out-of-line payloads. Shared TIFF/IFD builders
//! are exposed `pub(crate)` for `crate::dng`.

/// Geographic coordinates and UTC timestamp for the EXIF GPS IFD.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GpsData {
    pub latitude: f64,
    pub longitude: f64,
    pub altitude: Option<f64>,
    pub timestamp: i64,
}

/// Camera and capture metadata embedded in JPEG APP1 EXIF and DNG files.
#[derive(Clone, Debug, Default)]
pub struct ExifMetadata {
    pub make: String,
    pub model: String,
    pub software: String,
    pub timestamp_secs: Option<i64>,
    pub exposure_us: f32,
    pub iso: u32,
    pub ev_bias: f32,
    pub wb_auto: bool,
    pub wb_kelvin: Option<u32>,
    pub digital_zoom: f32,
    pub flash_fired: bool,
    pub width: u32,
    pub height: u32,
    pub gps: Option<GpsData>,
}

// TIFF field types (TIFF 6.0 / EXIF 2.32).
pub(crate) const TYPE_BYTE: u16 = 1;
pub(crate) const TYPE_ASCII: u16 = 2;
pub(crate) const TYPE_SHORT: u16 = 3;
pub(crate) const TYPE_LONG: u16 = 4;
pub(crate) const TYPE_RATIONAL: u16 = 5;
pub(crate) const TYPE_UNDEFINED: u16 = 7;
pub(crate) const TYPE_SRATIONAL: u16 = 10;

// IFD0 tags.
pub(crate) const TAG_MAKE: u16 = 0x010F;
pub(crate) const TAG_MODEL: u16 = 0x0110;
pub(crate) const TAG_ORIENTATION: u16 = 0x0112;
pub(crate) const TAG_SOFTWARE: u16 = 0x0131;
pub(crate) const TAG_DATETIME: u16 = 0x0132;
pub(crate) const TAG_EXIF_IFD: u16 = 0x8769;
pub(crate) const TAG_GPS_IFD: u16 = 0x8825;

// ExifIFD tags.
const TAG_EXPOSURE_TIME: u16 = 0x829A;
const TAG_ISO_SPEED_RATINGS: u16 = 0x8827;
const TAG_EXIF_VERSION: u16 = 0x9000;
const TAG_DATETIME_ORIGINAL: u16 = 0x9003;
const TAG_DATETIME_DIGITIZED: u16 = 0x9004;
const TAG_EXPOSURE_BIAS_VALUE: u16 = 0x9204;
const TAG_FLASH: u16 = 0x9209;
const TAG_PIXEL_X_DIMENSION: u16 = 0xA002;
const TAG_PIXEL_Y_DIMENSION: u16 = 0xA003;
const TAG_WHITE_BALANCE: u16 = 0xA403;
const TAG_DIGITAL_ZOOM_RATIO: u16 = 0xA404;

// GPSInfoIFD tags.
const TAG_GPS_VERSION_ID: u16 = 0x0000;
const TAG_GPS_LATITUDE_REF: u16 = 0x0001;
const TAG_GPS_LATITUDE: u16 = 0x0002;
const TAG_GPS_LONGITUDE_REF: u16 = 0x0003;
const TAG_GPS_LONGITUDE: u16 = 0x0004;
const TAG_GPS_ALTITUDE_REF: u16 = 0x0005;
const TAG_GPS_ALTITUDE: u16 = 0x0006;
const TAG_GPS_TIMESTAMP: u16 = 0x0007;
const TAG_GPS_DATESTAMP: u16 = 0x001D;

/// Maximum ASCII string bytes (excluding NUL) so an APP1 segment stays well
/// under the 65535-byte JPEG marker limit.
const MAX_ASCII_BYTES: usize = 4095;

#[derive(Clone, Debug)]
struct IfdEntry {
    tag: u16,
    field_type: u16,
    count: u32,
    data: Vec<u8>,
}

/// Builder for a single little-endian TIFF Image File Directory.
#[derive(Clone, Debug, Default)]
pub(crate) struct Ifd {
    entries: Vec<IfdEntry>,
}

impl Ifd {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn push(&mut self, tag: u16, field_type: u16, count: u32, data: Vec<u8>) {
        self.entries.push(IfdEntry {
            tag,
            field_type,
            count,
            data,
        });
    }

    pub(crate) fn push_bytes(&mut self, tag: u16, values: &[u8]) {
        self.push(tag, TYPE_BYTE, values.len() as u32, values.to_vec());
    }

    pub(crate) fn push_undefined(&mut self, tag: u16, values: &[u8]) {
        self.push(tag, TYPE_UNDEFINED, values.len() as u32, values.to_vec());
    }

    pub(crate) fn push_ascii(&mut self, tag: u16, text: &str) {
        let mut bytes: Vec<u8> = text.bytes().filter(|&b| b != 0).collect();
        if bytes.len() > MAX_ASCII_BYTES {
            bytes.truncate(MAX_ASCII_BYTES);
        }
        bytes.push(0);
        let count = bytes.len() as u32;
        self.push(tag, TYPE_ASCII, count, bytes);
    }

    pub(crate) fn push_short(&mut self, tag: u16, value: u16) {
        self.push(tag, TYPE_SHORT, 1, value.to_le_bytes().to_vec());
    }

    pub(crate) fn push_shorts(&mut self, tag: u16, values: &[u16]) {
        let mut data = Vec::with_capacity(values.len() * 2);
        for &v in values {
            data.extend_from_slice(&v.to_le_bytes());
        }
        self.push(tag, TYPE_SHORT, values.len() as u32, data);
    }

    pub(crate) fn push_long(&mut self, tag: u16, value: u32) {
        self.push(tag, TYPE_LONG, 1, value.to_le_bytes().to_vec());
    }

    pub(crate) fn set_long(&mut self, tag: u16, value: u32) {
        let entry = self
            .entries
            .iter_mut()
            .find(|entry| entry.tag == tag)
            .expect("TIFF LONG tag must exist before updating");
        debug_assert_eq!(entry.field_type, TYPE_LONG);
        debug_assert_eq!(entry.count, 1);
        entry.data = value.to_le_bytes().to_vec();
    }

    pub(crate) fn push_rational(&mut self, tag: u16, num: u32, den: u32) {
        self.push_rationals(tag, &[(num, den)]);
    }

    pub(crate) fn push_rationals(&mut self, tag: u16, values: &[(u32, u32)]) {
        let mut data = Vec::with_capacity(values.len() * 8);
        for &(num, den) in values {
            data.extend_from_slice(&num.to_le_bytes());
            data.extend_from_slice(&den.to_le_bytes());
        }
        self.push(tag, TYPE_RATIONAL, values.len() as u32, data);
    }

    pub(crate) fn push_srational(&mut self, tag: u16, num: i32, den: i32) {
        self.push_srationals(tag, &[(num, den)]);
    }

    pub(crate) fn push_srationals(&mut self, tag: u16, values: &[(i32, i32)]) {
        let mut data = Vec::with_capacity(values.len() * 8);
        for &(num, den) in values {
            data.extend_from_slice(&num.to_le_bytes());
            data.extend_from_slice(&den.to_le_bytes());
        }
        self.push(tag, TYPE_SRATIONAL, values.len() as u32, data);
    }

    /// Exact byte length of this IFD block (entries + next offset + padded
    /// out-of-line payloads). Always even so subsequent IFDs stay word-aligned.
    pub(crate) fn serialized_len(&self) -> usize {
        let dir_size = 2 + 12 * self.entries.len() + 4;
        let ool_size: usize = self
            .entries
            .iter()
            .filter(|entry| entry.data.len() > 4)
            .map(|entry| (entry.data.len() + 1) & !1)
            .sum();
        dir_size + ool_size
    }

    /// Writes this IFD into `out` assuming it begins at `base_offset` from the
    /// start of the TIFF header. Entries are sorted by ascending tag ID.
    pub(crate) fn write_into(&mut self, base_offset: u32, out: &mut Vec<u8>) {
        self.entries.sort_by_key(|entry| entry.tag);
        debug_assert!(
            self.entries
                .windows(2)
                .all(|pair| pair[0].tag < pair[1].tag),
            "duplicate TIFF tags in IFD"
        );
        let start = out.len();
        let count = u16::try_from(self.entries.len()).expect("IFD entry count fits in u16");
        out.extend_from_slice(&count.to_le_bytes());

        let dir_size = 2 + 12 * self.entries.len() + 4;
        let mut next_data_offset = base_offset + dir_size as u32;
        let mut ool = Vec::new();

        for entry in &self.entries {
            out.extend_from_slice(&entry.tag.to_le_bytes());
            out.extend_from_slice(&entry.field_type.to_le_bytes());
            out.extend_from_slice(&entry.count.to_le_bytes());
            if entry.data.len() <= 4 {
                let mut inline = [0u8; 4];
                inline[..entry.data.len()].copy_from_slice(&entry.data);
                out.extend_from_slice(&inline);
            } else {
                out.extend_from_slice(&next_data_offset.to_le_bytes());
                ool.extend_from_slice(&entry.data);
                if entry.data.len() & 1 != 0 {
                    ool.push(0);
                }
                next_data_offset += ((entry.data.len() + 1) & !1) as u32;
            }
        }

        // Next IFD offset (0 = no following IFD).
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&ool);
        debug_assert_eq!(out.len() - start, self.serialized_len());
    }
}

/// Writes the 8-byte little-endian TIFF header (`II`, 42, IFD0 at offset 8).
pub(crate) fn write_tiff_header(out: &mut Vec<u8>) {
    out.extend_from_slice(b"II");
    out.extend_from_slice(&42u16.to_le_bytes());
    out.extend_from_slice(&8u32.to_le_bytes());
}

/// Formats `timestamp_secs` as local `"YYYY:MM:DD HH:MM:SS"` using
/// `libc::localtime_r`, falling back to UTC if local conversion fails.
pub(crate) fn format_exif_datetime(timestamp_secs: i64) -> Option<String> {
    let tm = unix_to_local_tm(timestamp_secs).or_else(|| unix_to_utc_tm(timestamp_secs))?;
    let year = (tm.tm_year + 1900).clamp(0, 9999);
    let month = (tm.tm_mon + 1).clamp(1, 12);
    let day = tm.tm_mday.clamp(1, 31);
    let hour = tm.tm_hour.clamp(0, 23);
    let minute = tm.tm_min.clamp(0, 59);
    let second = tm.tm_sec.clamp(0, 59);
    Some(format!(
        "{year:04}:{month:02}:{day:02} {hour:02}:{minute:02}:{second:02}"
    ))
}

fn unix_to_local_tm(secs: i64) -> Option<libc::tm> {
    #[allow(clippy::useless_conversion)]
    let time: libc::time_t = secs.try_into().ok()?;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ptr = unsafe { libc::localtime_r(&time, &mut tm) };
    if ptr.is_null() { None } else { Some(tm) }
}

fn unix_to_utc_tm(secs: i64) -> Option<libc::tm> {
    #[allow(clippy::useless_conversion)]
    let time: libc::time_t = secs.try_into().ok()?;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ptr = unsafe { libc::gmtime_r(&time, &mut tm) };
    if ptr.is_null() { None } else { Some(tm) }
}

fn gcd_u64(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

pub(crate) fn reduce_rational(num: u32, den: u32) -> (u32, u32) {
    if den == 0 || num == 0 {
        return (0, 1);
    }
    let g = gcd_u64(num as u64, den as u64) as u32;
    (num / g, den / g)
}

pub(crate) fn reduce_srational(num: i32, den: i32) -> (i32, i32) {
    if den == 0 || num == 0 {
        return (0, 1);
    }
    let (num, den) = if den < 0 {
        (num.saturating_neg(), den.saturating_neg())
    } else {
        (num, den)
    };
    let g = gcd_u64(num.unsigned_abs() as u64, den.unsigned_abs() as u64) as i32;
    (num / g, den / g)
}

fn exposure_us_to_rational(exposure_us: f32) -> Option<(u32, u32)> {
    if !exposure_us.is_finite() || exposure_us <= 0.0 {
        return None;
    }
    let us = exposure_us as f64;
    if us < 1.0 {
        let den = (1_000_000.0 / us).round().clamp(1.0, u32::MAX as f64) as u32;
        Some((1, den))
    } else if us <= u32::MAX as f64 {
        Some(reduce_rational(us.round() as u32, 1_000_000))
    } else {
        let secs = (us / 1_000_000.0).round().clamp(1.0, u32::MAX as f64) as u32;
        Some((secs, 1))
    }
}

fn ev_bias_to_srational(ev_bias: f32) -> (i32, i32) {
    if !ev_bias.is_finite() {
        return (0, 1);
    }
    let scaled = (ev_bias.clamp(-100.0, 100.0) as f64 * 1000.0).round() as i32;
    reduce_srational(scaled, 1000)
}

fn digital_zoom_to_rational(zoom: f32) -> (u32, u32) {
    if !zoom.is_finite() || zoom <= 0.0 {
        return (0, 1);
    }
    let scaled = (zoom.min(1000.0) as f64 * 1000.0).round() as u32;
    reduce_rational(scaled.max(1), 1000)
}

/// Converts non-negative decimal degrees into `[deg/1, min/1, sec]` rationals
/// with 0.0001 arcsecond precision and proper carry so minutes and seconds stay
/// strictly below 60.
fn dms_rationals(degrees: f64) -> [(u32, u32); 3] {
    let total_ticks = (degrees.abs().min(360.0) * 3600.0 * 10_000.0).round() as u64;
    let deg = (total_ticks / 36_000_000) as u32;
    let rem = total_ticks % 36_000_000;
    let min = (rem / 600_000) as u32;
    let sec_ticks = (rem % 600_000) as u32;
    [(deg, 1), (min, 1), reduce_rational(sec_ticks, 10_000)]
}

/// Builds the ExifIFD shared by JPEG EXIF and DNG files.
pub(crate) fn build_exif_ifd(meta: &ExifMetadata, datetime: Option<&str>) -> Ifd {
    let mut ifd = Ifd::new();
    if let Some((num, den)) = exposure_us_to_rational(meta.exposure_us) {
        ifd.push_rational(TAG_EXPOSURE_TIME, num, den);
    }
    ifd.push_short(TAG_ISO_SPEED_RATINGS, meta.iso.clamp(1, 65535) as u16);
    ifd.push_undefined(TAG_EXIF_VERSION, b"0232");
    if let Some(dt) = datetime {
        ifd.push_ascii(TAG_DATETIME_ORIGINAL, dt);
        ifd.push_ascii(TAG_DATETIME_DIGITIZED, dt);
    }
    let (ev_num, ev_den) = ev_bias_to_srational(meta.ev_bias);
    ifd.push_srational(TAG_EXPOSURE_BIAS_VALUE, ev_num, ev_den);
    ifd.push_short(TAG_FLASH, if meta.flash_fired { 1 } else { 0 });
    ifd.push_long(TAG_PIXEL_X_DIMENSION, meta.width);
    ifd.push_long(TAG_PIXEL_Y_DIMENSION, meta.height);
    ifd.push_short(TAG_WHITE_BALANCE, if meta.wb_auto { 0 } else { 1 });
    let (dz_num, dz_den) = digital_zoom_to_rational(meta.digital_zoom);
    ifd.push_rational(TAG_DIGITAL_ZOOM_RATIO, dz_num, dz_den);
    ifd
}

/// Builds the GPSInfoIFD when `meta.gps` is present with finite coordinates.
pub(crate) fn build_gps_ifd(meta: &ExifMetadata) -> Option<Ifd> {
    let gps = meta.gps.as_ref()?;
    if !gps.latitude.is_finite() || !gps.longitude.is_finite() {
        return None;
    }

    let mut ifd = Ifd::new();
    ifd.push_bytes(TAG_GPS_VERSION_ID, &[2, 3, 0, 0]);
    ifd.push_ascii(
        TAG_GPS_LATITUDE_REF,
        if gps.latitude < 0.0 { "S" } else { "N" },
    );
    ifd.push_rationals(TAG_GPS_LATITUDE, &dms_rationals(gps.latitude));
    ifd.push_ascii(
        TAG_GPS_LONGITUDE_REF,
        if gps.longitude < 0.0 { "W" } else { "E" },
    );
    ifd.push_rationals(TAG_GPS_LONGITUDE, &dms_rationals(gps.longitude));

    if let Some(altitude) = gps.altitude
        && altitude.is_finite()
    {
        ifd.push_bytes(TAG_GPS_ALTITUDE_REF, &[if altitude < 0.0 { 1 } else { 0 }]);
        let mm = (altitude.abs().min(1_000_000.0) * 1000.0).round() as u32;
        let (num, den) = reduce_rational(mm, 1000);
        ifd.push_rational(TAG_GPS_ALTITUDE, num, den);
    }

    if let Some(tm) = unix_to_utc_tm(gps.timestamp) {
        let hour = tm.tm_hour.clamp(0, 23) as u32;
        let minute = tm.tm_min.clamp(0, 59) as u32;
        let second = tm.tm_sec.clamp(0, 59) as u32;
        ifd.push_rationals(TAG_GPS_TIMESTAMP, &[(hour, 1), (minute, 1), (second, 1)]);

        let year = (tm.tm_year + 1900).clamp(0, 9999);
        let month = (tm.tm_mon + 1).clamp(1, 12);
        let day = tm.tm_mday.clamp(1, 31);
        let datestamp = format!("{year:04}:{month:02}:{day:02}");
        ifd.push_ascii(TAG_GPS_DATESTAMP, &datestamp);
    }

    Some(ifd)
}

/// Builds a complete TIFF payload for JPEG EXIF (`II`, 42, IFD0, ExifIFD,
/// optional GPSInfoIFD).
fn build_tiff(meta: &ExifMetadata) -> Vec<u8> {
    let datetime = meta.timestamp_secs.and_then(format_exif_datetime);
    let mut exif_ifd = build_exif_ifd(meta, datetime.as_deref());
    let mut gps_ifd = build_gps_ifd(meta);

    let mut ifd0 = Ifd::new();
    if !meta.make.is_empty() {
        ifd0.push_ascii(TAG_MAKE, &meta.make);
    }
    if !meta.model.is_empty() {
        ifd0.push_ascii(TAG_MODEL, &meta.model);
    }
    ifd0.push_short(TAG_ORIENTATION, 1);
    if !meta.software.is_empty() {
        ifd0.push_ascii(TAG_SOFTWARE, &meta.software);
    }
    if let Some(dt) = datetime.as_deref() {
        ifd0.push_ascii(TAG_DATETIME, dt);
    }
    ifd0.push_long(TAG_EXIF_IFD, 0);
    if gps_ifd.is_some() {
        ifd0.push_long(TAG_GPS_IFD, 0);
    }

    let ifd0_offset: u32 = 8;
    let exif_offset: u32 = ifd0_offset + ifd0.serialized_len() as u32;
    ifd0.set_long(TAG_EXIF_IFD, exif_offset);

    let gps_offset: u32 = exif_offset + exif_ifd.serialized_len() as u32;
    if gps_ifd.is_some() {
        ifd0.set_long(TAG_GPS_IFD, gps_offset);
    }

    let total_len = gps_offset as usize + gps_ifd.as_ref().map_or(0, Ifd::serialized_len);
    let mut tiff = Vec::with_capacity(total_len);
    write_tiff_header(&mut tiff);
    ifd0.write_into(ifd0_offset, &mut tiff);
    exif_ifd.write_into(exif_offset, &mut tiff);
    if let Some(gps) = gps_ifd.as_mut() {
        gps.write_into(gps_offset, &mut tiff);
    }
    debug_assert_eq!(tiff.len(), total_len);
    tiff
}

/// Builds a complete JPEG APP1 marker segment (`FF E1 <len> Exif\0\0 <TIFF...>`).
pub fn build_app1(meta: &ExifMetadata) -> Vec<u8> {
    let tiff = build_tiff(meta);
    let segment_len = u16::try_from(2 + 6 + tiff.len()).expect("EXIF APP1 fits in 64 KiB");
    let mut app1 = Vec::with_capacity(2 + segment_len as usize);
    app1.extend_from_slice(&[0xFF, 0xE1]);
    app1.extend_from_slice(&segment_len.to_be_bytes());
    app1.extend_from_slice(b"Exif\0\0");
    app1.extend_from_slice(&tiff);
    app1
}

/// Injects the EXIF APP1 segment right after JPEG SOI (`FF D8`).
/// If `jpeg` does not start with `FF D8`, returns `jpeg.to_vec()`.
pub fn inject_exif(jpeg: &[u8], meta: &ExifMetadata) -> Vec<u8> {
    if jpeg.len() < 2 || jpeg[0] != 0xFF || jpeg[1] != 0xD8 {
        return jpeg.to_vec();
    }
    let app1 = build_app1(meta);
    let mut out = Vec::with_capacity(jpeg.len() + app1.len());
    out.extend_from_slice(&jpeg[..2]);
    out.extend_from_slice(&app1);
    out.extend_from_slice(&jpeg[2..]);
    out
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[derive(Debug)]
    struct ParsedEntry {
        tag: u16,
        field_type: u16,
        count: u32,
        bytes: Vec<u8>,
    }

    fn type_unit_size(field_type: u16) -> usize {
        match field_type {
            TYPE_BYTE | TYPE_ASCII | TYPE_UNDEFINED => 1,
            TYPE_SHORT => 2,
            TYPE_LONG => 4,
            TYPE_RATIONAL | TYPE_SRATIONAL => 8,
            other => panic!("unexpected TIFF type {other}"),
        }
    }

    fn parse_ifd(tiff: &[u8], offset: usize) -> (Vec<ParsedEntry>, u32) {
        let count = u16::from_le_bytes([tiff[offset], tiff[offset + 1]]) as usize;
        let mut entries = Vec::with_capacity(count);
        let mut cursor = offset + 2;
        for _ in 0..count {
            let tag = u16::from_le_bytes([tiff[cursor], tiff[cursor + 1]]);
            let field_type = u16::from_le_bytes([tiff[cursor + 2], tiff[cursor + 3]]);
            let val_count = u32::from_le_bytes([
                tiff[cursor + 4],
                tiff[cursor + 5],
                tiff[cursor + 6],
                tiff[cursor + 7],
            ]);
            let byte_len = val_count as usize * type_unit_size(field_type);
            let bytes = if byte_len <= 4 {
                tiff[cursor + 8..cursor + 8 + byte_len].to_vec()
            } else {
                let data_off = u32::from_le_bytes([
                    tiff[cursor + 8],
                    tiff[cursor + 9],
                    tiff[cursor + 10],
                    tiff[cursor + 11],
                ]) as usize;
                assert_eq!(data_off % 2, 0, "TIFF out-of-line offset must be even");
                tiff[data_off..data_off + byte_len].to_vec()
            };
            entries.push(ParsedEntry {
                tag,
                field_type,
                count: val_count,
                bytes,
            });
            cursor += 12;
        }
        // Strictly ascending tag order is required by TIFF 6.0 / EXIF 2.32.
        for pair in entries.windows(2) {
            assert!(
                pair[0].tag < pair[1].tag,
                "tags out of ascending order: 0x{:04X} >= 0x{:04X}",
                pair[0].tag,
                pair[1].tag
            );
        }
        let next_ifd = u32::from_le_bytes([
            tiff[cursor],
            tiff[cursor + 1],
            tiff[cursor + 2],
            tiff[cursor + 3],
        ]);
        (entries, next_ifd)
    }

    fn as_map(entries: Vec<ParsedEntry>) -> BTreeMap<u16, ParsedEntry> {
        entries.into_iter().map(|e| (e.tag, e)).collect()
    }

    fn read_u16(entry: &ParsedEntry) -> u16 {
        assert_eq!(entry.field_type, TYPE_SHORT);
        assert_eq!(entry.count, 1);
        u16::from_le_bytes([entry.bytes[0], entry.bytes[1]])
    }

    fn read_u32(entry: &ParsedEntry) -> u32 {
        assert_eq!(entry.field_type, TYPE_LONG);
        assert_eq!(entry.count, 1);
        u32::from_le_bytes([
            entry.bytes[0],
            entry.bytes[1],
            entry.bytes[2],
            entry.bytes[3],
        ])
    }

    fn read_ascii(entry: &ParsedEntry) -> String {
        assert_eq!(entry.field_type, TYPE_ASCII);
        assert_eq!(*entry.bytes.last().unwrap(), 0);
        String::from_utf8(entry.bytes[..entry.bytes.len() - 1].to_vec()).unwrap()
    }

    fn read_rationals(entry: &ParsedEntry) -> Vec<(u32, u32)> {
        assert_eq!(entry.field_type, TYPE_RATIONAL);
        entry
            .bytes
            .chunks_exact(8)
            .map(|c| {
                (
                    u32::from_le_bytes([c[0], c[1], c[2], c[3]]),
                    u32::from_le_bytes([c[4], c[5], c[6], c[7]]),
                )
            })
            .collect()
    }

    fn read_srational(entry: &ParsedEntry) -> (i32, i32) {
        assert_eq!(entry.field_type, TYPE_SRATIONAL);
        assert_eq!(entry.count, 1);
        (
            i32::from_le_bytes([
                entry.bytes[0],
                entry.bytes[1],
                entry.bytes[2],
                entry.bytes[3],
            ]),
            i32::from_le_bytes([
                entry.bytes[4],
                entry.bytes[5],
                entry.bytes[6],
                entry.bytes[7],
            ]),
        )
    }

    #[test]
    fn full_metadata_and_gps_round_trip() {
        let meta = ExifMetadata {
            make: "OnePlus".into(),
            model: "IMX890".into(),
            software: "Denial Camera (braun)".into(),
            timestamp_secs: Some(1_700_000_000),
            exposure_us: 10_000.0,
            iso: 400,
            ev_bias: -1.5,
            wb_auto: false,
            wb_kelvin: Some(4200),
            digital_zoom: 2.5,
            flash_fired: true,
            width: 4096,
            height: 3072,
            gps: Some(GpsData {
                latitude: 37.7749,
                longitude: -122.4194,
                altitude: Some(52.5),
                timestamp: 1_700_000_000, // 2023-11-14 22:13:20 UTC
            }),
        };

        let app1 = build_app1(&meta);
        assert_eq!(&app1[0..2], &[0xFF, 0xE1]);
        let seg_len = u16::from_be_bytes([app1[2], app1[3]]) as usize;
        assert_eq!(seg_len + 2, app1.len());
        assert_eq!(&app1[4..10], b"Exif\0\0");

        let tiff = &app1[10..];
        assert_eq!(&tiff[0..2], b"II");
        assert_eq!(u16::from_le_bytes([tiff[2], tiff[3]]), 42);
        let ifd0_off = u32::from_le_bytes([tiff[4], tiff[5], tiff[6], tiff[7]]) as usize;
        assert_eq!(ifd0_off, 8);

        let (ifd0_entries, next0) = parse_ifd(tiff, ifd0_off);
        assert_eq!(next0, 0);
        let ifd0 = as_map(ifd0_entries);
        assert_eq!(read_ascii(&ifd0[&TAG_MAKE]), "OnePlus");
        assert_eq!(read_ascii(&ifd0[&TAG_MODEL]), "IMX890");
        assert_eq!(read_u16(&ifd0[&TAG_ORIENTATION]), 1);
        assert_eq!(read_ascii(&ifd0[&TAG_SOFTWARE]), "Denial Camera (braun)");
        let expected_dt = format_exif_datetime(1_700_000_000).unwrap();
        assert_eq!(read_ascii(&ifd0[&TAG_DATETIME]), expected_dt);

        let exif_off = read_u32(&ifd0[&TAG_EXIF_IFD]) as usize;
        let (exif_entries, next_exif) = parse_ifd(tiff, exif_off);
        assert_eq!(next_exif, 0);
        let exif = as_map(exif_entries);
        assert_eq!(read_rationals(&exif[&TAG_EXPOSURE_TIME]), vec![(1, 100)]);
        assert_eq!(read_u16(&exif[&TAG_ISO_SPEED_RATINGS]), 400);
        assert_eq!(exif[&TAG_EXIF_VERSION].field_type, TYPE_UNDEFINED);
        assert_eq!(exif[&TAG_EXIF_VERSION].bytes, b"0232");
        assert_eq!(read_ascii(&exif[&TAG_DATETIME_ORIGINAL]), expected_dt);
        assert_eq!(read_ascii(&exif[&TAG_DATETIME_DIGITIZED]), expected_dt);
        assert_eq!(read_srational(&exif[&TAG_EXPOSURE_BIAS_VALUE]), (-3, 2));
        assert_eq!(read_u16(&exif[&TAG_FLASH]), 1);
        assert_eq!(read_u32(&exif[&TAG_PIXEL_X_DIMENSION]), 4096);
        assert_eq!(read_u32(&exif[&TAG_PIXEL_Y_DIMENSION]), 3072);
        assert_eq!(read_u16(&exif[&TAG_WHITE_BALANCE]), 1);
        assert_eq!(read_rationals(&exif[&TAG_DIGITAL_ZOOM_RATIO]), vec![(5, 2)]);

        let gps_off = read_u32(&ifd0[&TAG_GPS_IFD]) as usize;
        let (gps_entries, next_gps) = parse_ifd(tiff, gps_off);
        assert_eq!(next_gps, 0);
        let gps = as_map(gps_entries);
        assert_eq!(gps[&TAG_GPS_VERSION_ID].bytes, vec![2, 3, 0, 0]);
        assert_eq!(read_ascii(&gps[&TAG_GPS_LATITUDE_REF]), "N");
        let lat = read_rationals(&gps[&TAG_GPS_LATITUDE]);
        let lat_deg = lat[0].0 as f64 / lat[0].1 as f64
            + (lat[1].0 as f64 / lat[1].1 as f64) / 60.0
            + (lat[2].0 as f64 / lat[2].1 as f64) / 3600.0;
        assert!((lat_deg - 37.7749).abs() < 1e-6, "lat_deg={lat_deg}");

        assert_eq!(read_ascii(&gps[&TAG_GPS_LONGITUDE_REF]), "W");
        let lon = read_rationals(&gps[&TAG_GPS_LONGITUDE]);
        let lon_deg = lon[0].0 as f64 / lon[0].1 as f64
            + (lon[1].0 as f64 / lon[1].1 as f64) / 60.0
            + (lon[2].0 as f64 / lon[2].1 as f64) / 3600.0;
        assert!((lon_deg - 122.4194).abs() < 1e-6, "lon_deg={lon_deg}");

        assert_eq!(gps[&TAG_GPS_ALTITUDE_REF].bytes, vec![0]);
        assert_eq!(read_rationals(&gps[&TAG_GPS_ALTITUDE]), vec![(105, 2)]);
        assert_eq!(
            read_rationals(&gps[&TAG_GPS_TIMESTAMP]),
            vec![(22, 1), (13, 1), (20, 1)]
        );
        assert_eq!(read_ascii(&gps[&TAG_GPS_DATESTAMP]), "2023:11:14");
    }

    #[test]
    fn gps_southern_hemisphere_and_below_sea_level() {
        let meta = ExifMetadata {
            gps: Some(GpsData {
                latitude: -33.8688,
                longitude: 151.2093,
                altitude: Some(-12.25),
                timestamp: 0, // 1970-01-01 00:00:00 UTC
            }),
            ..Default::default()
        };
        let app1 = build_app1(&meta);
        let tiff = &app1[10..];
        let (ifd0_entries, _) = parse_ifd(tiff, 8);
        let ifd0 = as_map(ifd0_entries);
        let gps_off = read_u32(&ifd0[&TAG_GPS_IFD]) as usize;
        let (gps_entries, _) = parse_ifd(tiff, gps_off);
        let gps = as_map(gps_entries);

        assert_eq!(read_ascii(&gps[&TAG_GPS_LATITUDE_REF]), "S");
        assert_eq!(read_ascii(&gps[&TAG_GPS_LONGITUDE_REF]), "E");
        assert_eq!(gps[&TAG_GPS_ALTITUDE_REF].bytes, vec![1]);
        assert_eq!(read_rationals(&gps[&TAG_GPS_ALTITUDE]), vec![(49, 4)]);
        assert_eq!(
            read_rationals(&gps[&TAG_GPS_TIMESTAMP]),
            vec![(0, 1), (0, 1), (0, 1)]
        );
        assert_eq!(read_ascii(&gps[&TAG_GPS_DATESTAMP]), "1970:01:01");
    }

    #[test]
    fn gps_omitted_when_absent_or_non_finite_and_altitude_optional() {
        let no_gps = build_app1(&ExifMetadata::default());
        let (ifd0, _) = parse_ifd(&no_gps[10..], 8);
        let ifd0 = as_map(ifd0);
        assert!(!ifd0.contains_key(&TAG_GPS_IFD));

        let nan_gps = build_app1(&ExifMetadata {
            gps: Some(GpsData {
                latitude: f64::NAN,
                longitude: 10.0,
                altitude: None,
                timestamp: 100,
            }),
            ..Default::default()
        });
        let (ifd0, _) = parse_ifd(&nan_gps[10..], 8);
        let ifd0 = as_map(ifd0);
        assert!(!ifd0.contains_key(&TAG_GPS_IFD));

        let no_alt = build_app1(&ExifMetadata {
            gps: Some(GpsData {
                latitude: 0.0,
                longitude: 0.0,
                altitude: None,
                timestamp: 100,
            }),
            ..Default::default()
        });
        let (ifd0, _) = parse_ifd(&no_alt[10..], 8);
        let ifd0 = as_map(ifd0);
        let gps_off = read_u32(&ifd0[&TAG_GPS_IFD]) as usize;
        let (gps, _) = parse_ifd(&no_alt[10..], gps_off);
        let gps = as_map(gps);
        assert!(!gps.contains_key(&TAG_GPS_ALTITUDE_REF));
        assert!(!gps.contains_key(&TAG_GPS_ALTITUDE));
    }

    #[test]
    fn iso_clamping_and_defaults() {
        let low = build_app1(&ExifMetadata {
            iso: 0,
            wb_auto: true,
            flash_fired: false,
            ..Default::default()
        });
        let (ifd0, _) = parse_ifd(&low[10..], 8);
        let exif_off = read_u32(&as_map(ifd0)[&TAG_EXIF_IFD]) as usize;
        let (exif, _) = parse_ifd(&low[10..], exif_off);
        let exif = as_map(exif);
        assert_eq!(read_u16(&exif[&TAG_ISO_SPEED_RATINGS]), 1);
        assert_eq!(read_u16(&exif[&TAG_WHITE_BALANCE]), 0);
        assert_eq!(read_u16(&exif[&TAG_FLASH]), 0);
        assert_eq!(read_rationals(&exif[&TAG_DIGITAL_ZOOM_RATIO]), vec![(0, 1)]);

        let high = build_app1(&ExifMetadata {
            iso: 200_000,
            ..Default::default()
        });
        let (ifd0, _) = parse_ifd(&high[10..], 8);
        let exif_off = read_u32(&as_map(ifd0)[&TAG_EXIF_IFD]) as usize;
        let (exif, _) = parse_ifd(&high[10..], exif_off);
        let exif = as_map(exif);
        assert_eq!(read_u16(&exif[&TAG_ISO_SPEED_RATINGS]), 65535);
    }

    #[test]
    fn inject_exif_handles_valid_and_invalid_jpeg() {
        let meta = ExifMetadata {
            make: "Denial".into(),
            model: "Phone".into(),
            width: 640,
            height: 480,
            ..Default::default()
        };
        let app1 = build_app1(&meta);

        let fake_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x02, 0xFF, 0xD9];
        let injected = inject_exif(&fake_jpeg, &meta);
        assert_eq!(&injected[0..2], &[0xFF, 0xD8]);
        assert_eq!(&injected[2..2 + app1.len()], app1.as_slice());
        assert_eq!(&injected[2 + app1.len()..], &fake_jpeg[2..]);

        let not_jpeg = vec![0x89, b'P', b'N', b'G'];
        assert_eq!(inject_exif(&not_jpeg, &meta), not_jpeg);
        assert_eq!(inject_exif(&[0xFF], &meta), vec![0xFF]);
        assert_eq!(inject_exif(&[], &meta), Vec::<u8>::new());
    }

    #[test]
    fn dms_carry_and_exposure_edge_cases() {
        assert_eq!(dms_rationals(37.999_999_99), [(38, 1), (0, 1), (0, 1)]);
        assert_eq!(dms_rationals(0.0), [(0, 1), (0, 1), (0, 1)]);
        assert_eq!(exposure_us_to_rational(2_500_000.0), Some((5, 2)));
        assert_eq!(exposure_us_to_rational(0.5), Some((1, 2_000_000)));
        assert_eq!(exposure_us_to_rational(0.0), None);
        assert_eq!(exposure_us_to_rational(-1.0), None);
        assert_eq!(exposure_us_to_rational(f32::NAN), None);
    }
}
