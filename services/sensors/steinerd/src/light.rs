//! Device-configured raw and dual ambient light processing.
//!
//! When the booted kernel's tail carries `steinerd/light`, steinerd reads
//! per-device sensor channel coefficients, optional rear cover-screen sensor
//! matching, OLED backlight leakage compensation, and illuminance mapping from
//! it. Without the file, steinerd stays on its standard `ambient_light` path.

use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};

use crate::ssc::{Attributes, attr};

/// The file a boot image may carry in its tail, under `/usr/lib/modules/<rel>/`.
pub const TAIL_FILE: &str = "steinerd/light";

const MAX_CONFIG_BYTES: u64 = 64 * 1024;
const MAX_CHANNEL_OFFSET: usize = 64;
const MAX_DATA_TYPE_LEN: usize = 64;
const NON_LIGHT_BUILTIN_DATA_TYPES: &[&str] = &[
    "accel",
    "gyro",
    "gyro_cal",
    "mag",
    "mag_cal",
    "rotv",
    "proximity",
];
const BUILTIN_DATA_TYPES: &[&str] = &[
    "accel",
    "gyro",
    "gyro_cal",
    "mag",
    "mag_cal",
    "rotv",
    "ambient_light",
    "wise_rgb",
    "color",
    "proximity",
];
const DEFAULT_IR_THRESHOLD: f32 = 0.1;
const DEFAULT_CLEAR_SCALE: f32 = 0.25;

/// First sample above this lux after reset waits for one confirming sample
/// (publishing `min(first, second)`) so single-frame wake/AGC spikes cannot
/// blast the screen to full brightness.
const STARTUP_CONFIRM_THRESHOLD_LUX: f32 = 250.0;

/// CRGB-to-lux conversion parameters for one raw ambient light sensor.
#[derive(Clone, Debug, PartialEq)]
pub struct CrgbModel {
    pub offset: usize,
    pub lo_ir: [f32; 4],
    pub hi_ir: [f32; 4],
    pub ir_threshold: f32,
    pub clear_scale: f32,
}

impl CrgbModel {
    /// Converts raw `[C, R, G, B]` counts to illuminance in lux using the
    /// configured low-IR and high-IR linear models.
    pub fn crgb_to_lux(&self, c: f32, r: f32, g: f32, b: f32) -> Option<f32> {
        if !c.is_finite()
            || !r.is_finite()
            || !g.is_finite()
            || !b.is_finite()
            || c < 0.0
            || r < 0.0
            || g < 0.0
            || b < 0.0
        {
            return None;
        }
        let lo_ir =
            self.lo_ir[0] * c + self.lo_ir[1] * r + self.lo_ir[2] * g + self.lo_ir[3] * b;
        let hi_ir =
            self.hi_ir[0] * c + self.hi_ir[1] * r + self.hi_ir[2] * g + self.hi_ir[3] * b;
        // Strong infrared light, or a non-positive low-IR estimate, takes the
        // high-IR curve.
        let lux = if (c > 0.0 && (c - (r + g + b)).max(0.0) / c > self.ir_threshold)
            || lo_ir <= 0.0
        {
            hi_ir
        } else {
            lo_ir
        };
        lux.is_finite().then_some(lux.max(0.0))
    }

    /// Reads the configured 4-channel slice `[C, R, G, B]` (or single Clear
    /// channel fallback) starting at `self.offset`. Never falls back to other
    /// channel offsets on legitimate near-zero dark-room counts.
    pub fn lux_from_samples(&self, values: &[f32]) -> Option<f32> {
        let end = self.offset.checked_add(4)?;
        if let Some(&[c, r, g, b]) = values.get(self.offset..end) {
            return self.crgb_to_lux(c, r, g, b);
        }
        let clear = *values.get(self.offset)?;
        let lux = clear * self.clear_scale;
        (lux.is_finite() && lux >= 0.0).then_some(lux)
    }
}

/// Optional rear/cover ambient light sensor discovered dynamically by
/// attributes.
#[derive(Clone, Debug, PartialEq)]
pub struct BackSensorConfig {
    /// Optional SSC data type to query instead of enumerating all UIDs.
    pub data_type: Option<String>,
    /// Optional case-insensitive substring match against `attr::VENDOR`.
    pub vendor: Option<String>,
    /// Required substring match against `attr::NAME`.
    pub name: String,
    pub crgb: CrgbModel,
    /// Piecewise-linear `(lux, scale)` table scaling the rear sensor's
    /// contribution while the clamshell is unfolded. Empty means scale 1.0.
    pub open_scale: Vec<(f32, f32)>,
}

impl BackSensorConfig {
    pub fn matches(&self, attrs: &Attributes) -> bool {
        if let Some(vendor) = &self.vendor {
            let actual = attrs.str(attr::VENDOR).unwrap_or("").to_ascii_lowercase();
            if !actual.contains(vendor) {
                return false;
            }
        }
        attrs.str(attr::NAME).unwrap_or("").contains(&self.name)
    }

    /// Scales the rear sensor's contribution while unfolded.
    pub fn open_effective_lux(&self, back: f32) -> f32 {
        if !back.is_finite() || back <= 0.0 {
            return 0.0;
        }
        let scale = if self.open_scale.is_empty() {
            1.0
        } else {
            piecewise_linear(&self.open_scale, back)
        };
        back * scale
    }
}

/// Quadratic under-display OLED panel leakage subtraction model:
/// `min_lux + span_lux * (brightness / max_brightness)^2`.
#[derive(Clone, Debug, PartialEq)]
pub struct LeakageConfig {
    pub backlight: Option<PathBuf>,
    pub min_lux: f32,
    pub span_lux: f32,
    pub fallback_lux: f32,
}

impl LeakageConfig {
    pub fn leakage_lux(&self, backlight_ratio: Option<f32>) -> f32 {
        match backlight_ratio {
            Some(r) if r.is_finite() => {
                let clamped = r.clamp(0.0, 1.0);
                self.min_lux + self.span_lux * clamped * clamped
            }
            _ => self.fallback_lux,
        }
    }

    pub fn current_leakage_lux(&self) -> f32 {
        let ratio = self
            .backlight
            .as_deref()
            .and_then(read_backlight_ratio_live);
        self.leakage_lux(ratio)
    }
}

/// Parsed `steinerd/light` boot-tail configuration.
#[derive(Clone, Debug, PartialEq)]
pub struct LightConfig {
    pub front_data_type: String,
    pub front: CrgbModel,
    pub back: Option<BackSensorConfig>,
    pub leakage: Option<LeakageConfig>,
    /// Optional piecewise-linear `(real_lux, mapped_lux)` response curve.
    pub curve: Vec<(f32, f32)>,
}

impl LightConfig {
    /// Loads `steinerd/light` from the booted kernel's boot tail. Returns
    /// `None` quietly when the file does not exist; logs and falls back to
    /// `None` on I/O or parse errors.
    pub fn load() -> Option<Self> {
        let release = fs::read_to_string("/proc/sys/kernel/osrelease").ok()?;
        let path = Path::new("/usr/lib/modules")
            .join(release.trim())
            .join(TAIL_FILE);
        Self::load_from(&path)
    }

    pub(crate) fn load_from(path: &Path) -> Option<Self> {
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return None,
            Err(e) => {
                eprintln!("steinerd: {}: {e}", path.display());
                return None;
            }
        };
        let meta = match file.metadata() {
            Ok(meta) => meta,
            Err(e) => {
                eprintln!("steinerd: {}: {e}", path.display());
                return None;
            }
        };
        if !meta.is_file() {
            eprintln!("steinerd: {}: not a regular file", path.display());
            return None;
        }
        let mut text = String::new();
        if let Err(e) = file.take(MAX_CONFIG_BYTES + 1).read_to_string(&mut text) {
            eprintln!("steinerd: {}: {e}", path.display());
            return None;
        }
        if text.len() as u64 > MAX_CONFIG_BYTES {
            eprintln!(
                "steinerd: {}: exceeds {MAX_CONFIG_BYTES} bytes",
                path.display()
            );
            return None;
        }
        match Self::parse(&text) {
            Ok(cfg) => Some(cfg),
            Err(e) => {
                eprintln!("steinerd: {}: {e}", path.display());
                None
            }
        }
    }

    /// Parses a `steinerd/light` text file (`key value...` per line, `#`
    /// comments).
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut front_data_type: Option<String> = None;
        let mut front_offset: Option<usize> = None;
        let mut front_lo_ir: Option<[f32; 4]> = None;
        let mut front_hi_ir: Option<[f32; 4]> = None;
        let mut front_ir_threshold: Option<f32> = None;
        let mut front_clear_scale: Option<f32> = None;

        let mut back_seen = false;
        let mut back_data_type: Option<String> = None;
        let mut back_vendor: Option<String> = None;
        let mut back_name: Option<String> = None;
        let mut back_offset: Option<usize> = None;
        let mut back_lo_ir: Option<[f32; 4]> = None;
        let mut back_hi_ir: Option<[f32; 4]> = None;
        let mut back_ir_threshold: Option<f32> = None;
        let mut back_clear_scale: Option<f32> = None;
        let mut open_scale: Vec<(f32, f32)> = Vec::new();

        let mut backlight: Option<PathBuf> = None;
        let mut leakage: Option<(f32, f32, f32)> = None;
        let mut curve: Vec<(f32, f32)> = Vec::new();

        for (index, raw) in text.lines().enumerate() {
            let line_no = index + 1;
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, rest)) = line.split_once(char::is_whitespace) else {
                return Err(format!("line {line_no}: missing value for {line:?}"));
            };
            let val = rest.trim();
            if val.is_empty() {
                return Err(format!("line {line_no}: empty value for {key:?}"));
            }
            match key {
                "front_data_type" => {
                    reject_duplicate(&front_data_type, key, line_no)?;
                    let dt = parse_data_type(val, key, line_no)?;
                    if BUILTIN_DATA_TYPES.contains(&dt.as_str()) {
                        return Err(format!(
                            "line {line_no}: front_data_type {dt:?} conflicts with a built-in sensor"
                        ));
                    }
                    front_data_type = Some(dt);
                }
                "front_offset" => {
                    reject_duplicate(&front_offset, key, line_no)?;
                    front_offset = Some(parse_offset(val, key, line_no)?);
                }
                "front_lo_ir" => {
                    reject_duplicate(&front_lo_ir, key, line_no)?;
                    front_lo_ir = Some(parse_quad(val, key, line_no)?);
                }
                "front_hi_ir" => {
                    reject_duplicate(&front_hi_ir, key, line_no)?;
                    front_hi_ir = Some(parse_quad(val, key, line_no)?);
                }
                "front_ir_threshold" => {
                    reject_duplicate(&front_ir_threshold, key, line_no)?;
                    front_ir_threshold = Some(parse_unit_ratio(val, key, line_no)?);
                }
                "front_clear_scale" => {
                    reject_duplicate(&front_clear_scale, key, line_no)?;
                    front_clear_scale = Some(parse_positive_f32(val, key, line_no)?);
                }
                "back_data_type" => {
                    back_seen = true;
                    reject_duplicate(&back_data_type, key, line_no)?;
                    let dt = parse_data_type(val, key, line_no)?;
                    if NON_LIGHT_BUILTIN_DATA_TYPES.contains(&dt.as_str()) {
                        return Err(format!(
                            "line {line_no}: back_data_type {dt:?} conflicts with a non-light built-in sensor"
                        ));
                    }
                    back_data_type = Some(dt);
                }
                "back_vendor" => {
                    back_seen = true;
                    reject_duplicate(&back_vendor, key, line_no)?;
                    back_vendor = Some(val.to_ascii_lowercase());
                }
                "back_name" => {
                    back_seen = true;
                    reject_duplicate(&back_name, key, line_no)?;
                    back_name = Some(val.to_owned());
                }
                "back_offset" => {
                    back_seen = true;
                    reject_duplicate(&back_offset, key, line_no)?;
                    back_offset = Some(parse_offset(val, key, line_no)?);
                }
                "back_lo_ir" => {
                    back_seen = true;
                    reject_duplicate(&back_lo_ir, key, line_no)?;
                    back_lo_ir = Some(parse_quad(val, key, line_no)?);
                }
                "back_hi_ir" => {
                    back_seen = true;
                    reject_duplicate(&back_hi_ir, key, line_no)?;
                    back_hi_ir = Some(parse_quad(val, key, line_no)?);
                }
                "back_ir_threshold" => {
                    back_seen = true;
                    reject_duplicate(&back_ir_threshold, key, line_no)?;
                    back_ir_threshold = Some(parse_unit_ratio(val, key, line_no)?);
                }
                "back_clear_scale" => {
                    back_seen = true;
                    reject_duplicate(&back_clear_scale, key, line_no)?;
                    back_clear_scale = Some(parse_positive_f32(val, key, line_no)?);
                }
                "open_back_scale" => {
                    let (lux, scale) = parse_pair(val, key, line_no)?;
                    if lux < 0.0 || !(0.0..=1.0).contains(&scale) {
                        return Err(format!(
                            "line {line_no}: open_back_scale expects lux >= 0 and scale in [0, 1]"
                        ));
                    }
                    if let Some(&(prev, _)) = open_scale.last()
                        && lux <= prev
                    {
                        return Err(format!(
                            "line {line_no}: open_back_scale lux must strictly increase"
                        ));
                    }
                    open_scale.push((lux, scale));
                }
                "backlight" => {
                    reject_duplicate(&backlight, key, line_no)?;
                    backlight = Some(parse_backlight_path(val, line_no)?);
                }
                "leakage" => {
                    reject_duplicate(&leakage, key, line_no)?;
                    let (min_lux, span_lux, fallback_lux) =
                        parse_triple_nonneg(val, key, line_no)?;
                    if !(min_lux + span_lux).is_finite() {
                        return Err(format!("line {line_no}: leakage sum overflows"));
                    }
                    leakage = Some((min_lux, span_lux, fallback_lux));
                }
                "curve" => {
                    let (real, mapped) = parse_pair(val, key, line_no)?;
                    if real < 0.0 || mapped < 0.0 {
                        return Err(format!(
                            "line {line_no}: curve points must be non-negative"
                        ));
                    }
                    if let Some(&(prev, _)) = curve.last()
                        && real <= prev
                    {
                        return Err(format!(
                            "line {line_no}: curve input lux must strictly increase"
                        ));
                    }
                    curve.push((real, mapped));
                }
                _ => return Err(format!("line {line_no}: unknown key {key:?}")),
            }
        }

        let front_data_type =
            front_data_type.ok_or_else(|| "missing required front_data_type".to_owned())?;
        let front = CrgbModel {
            offset: front_offset.unwrap_or(0),
            lo_ir: front_lo_ir.ok_or_else(|| "missing required front_lo_ir".to_owned())?,
            hi_ir: front_hi_ir.ok_or_else(|| "missing required front_hi_ir".to_owned())?,
            ir_threshold: front_ir_threshold.unwrap_or(DEFAULT_IR_THRESHOLD),
            clear_scale: front_clear_scale.unwrap_or(DEFAULT_CLEAR_SCALE),
        };

        let back = if back_seen {
            Some(BackSensorConfig {
                data_type: back_data_type,
                vendor: back_vendor,
                name: back_name
                    .ok_or_else(|| "back_* configuration requires back_name".to_owned())?,
                crgb: CrgbModel {
                    offset: back_offset.unwrap_or(0),
                    lo_ir: back_lo_ir
                        .ok_or_else(|| "back_* configuration requires back_lo_ir".to_owned())?,
                    hi_ir: back_hi_ir
                        .ok_or_else(|| "back_* configuration requires back_hi_ir".to_owned())?,
                    ir_threshold: back_ir_threshold.unwrap_or(DEFAULT_IR_THRESHOLD),
                    clear_scale: back_clear_scale.unwrap_or(DEFAULT_CLEAR_SCALE),
                },
                open_scale,
            })
        } else {
            if !open_scale.is_empty() {
                return Err("open_back_scale requires back_* sensor configuration".to_owned());
            }
            None
        };

        let leakage = match (backlight, leakage) {
            (Some(backlight), Some((min_lux, span_lux, fallback_lux))) => Some(LeakageConfig {
                backlight: Some(backlight),
                min_lux,
                span_lux,
                fallback_lux,
            }),
            (None, Some((min_lux, span_lux, fallback_lux))) => Some(LeakageConfig {
                backlight: None,
                min_lux,
                span_lux,
                fallback_lux,
            }),
            (Some(_), None) => {
                return Err("backlight requires leakage parameters".to_owned());
            }
            (None, None) => None,
        };

        if curve.len() == 1 {
            return Err("curve requires at least two points".to_owned());
        }

        Ok(Self {
            front_data_type,
            front,
            back,
            leakage,
            curve,
        })
    }

    /// Subtracts configured OLED backlight leakage from a raw front lux value.
    pub fn effective_front_lux(&self, raw_front: f32) -> f32 {
        match &self.leakage {
            Some(leakage) => (raw_front - leakage.current_leakage_lux()).max(0.0),
            None => raw_front.max(0.0),
        }
    }

    /// Scales the rear sensor while unfolded according to `open_back_scale`.
    pub fn open_back_effective_lux(&self, back: f32) -> f32 {
        match &self.back {
            Some(cfg) => cfg.open_effective_lux(back),
            None => {
                if back.is_finite() && back > 0.0 {
                    back
                } else {
                    0.0
                }
            }
        }
    }

    /// Fuses front and back readings according to clamshell lid state.
    pub fn fuse_front_back(
        &self,
        lid_closed: bool,
        front_eff: Option<f32>,
        back: Option<f32>,
    ) -> Option<f32> {
        if lid_closed {
            return back.or(front_eff);
        }
        match (front_eff, back) {
            (Some(f), Some(b)) => Some(f.max(self.open_back_effective_lux(b))),
            (Some(f), None) => Some(f),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    /// Maps physical lux through the configured piecewise-linear curve, or
    /// returns `real_lux.max(0.0)` unchanged when no curve is configured.
    pub fn map_lux(&self, real_lux: f32) -> f32 {
        if self.curve.is_empty() {
            return if real_lux.is_finite() {
                real_lux.max(0.0)
            } else {
                0.0
            };
        }
        piecewise_linear(&self.curve, real_lux)
    }
}

pub fn parse_backlight_ratio(brightness_raw: &str, max_raw: &str) -> Option<f32> {
    let val: f32 = brightness_raw.trim().parse().ok()?;
    let max: f32 = max_raw.trim().parse().ok()?;
    if !val.is_finite() || !max.is_finite() || max <= 0.0 {
        return None;
    }
    Some((val / max).clamp(0.0, 1.0))
}

pub(crate) fn read_backlight_ratio_at(dir: &Path) -> Option<f32> {
    let brightness = fs::read_to_string(dir.join("brightness")).ok()?;
    let max = fs::read_to_string(dir.join("max_brightness")).ok()?;
    parse_backlight_ratio(&brightness, &max)
}

#[cfg(not(test))]
fn read_backlight_ratio_live(dir: &Path) -> Option<f32> {
    read_backlight_ratio_at(dir)
}

#[cfg(test)]
fn read_backlight_ratio_live(_dir: &Path) -> Option<f32> {
    None
}

fn piecewise_linear(points: &[(f32, f32)], x: f32) -> f32 {
    if !x.is_finite() || x <= points[0].0 {
        return points[0].1;
    }
    let last = *points.last().expect("piecewise_linear requires >= 1 point");
    if x >= last.0 {
        return last.1;
    }
    let idx = points.partition_point(|&(px, _)| px <= x);
    let (x0, y0) = points[idx - 1];
    let (x1, y1) = points[idx];
    let t = (x - x0) / (x1 - x0);
    y0 + t * (y1 - y0)
}

fn reject_duplicate<T>(slot: &Option<T>, key: &str, line_no: usize) -> Result<(), String> {
    if slot.is_some() {
        return Err(format!("line {line_no}: duplicate {key:?}"));
    }
    Ok(())
}

fn parse_data_type(val: &str, key: &str, line_no: usize) -> Result<String, String> {
    if val.is_empty()
        || val.len() > MAX_DATA_TYPE_LEN
        || !val
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err(format!("line {line_no}: invalid {key} {val:?}"));
    }
    Ok(val.to_owned())
}

fn parse_offset(val: &str, key: &str, line_no: usize) -> Result<usize, String> {
    let n: usize = val
        .parse()
        .map_err(|_| format!("line {line_no}: invalid {key} {val:?}"))?;
    if n > MAX_CHANNEL_OFFSET {
        return Err(format!(
            "line {line_no}: {key} {n} exceeds {MAX_CHANNEL_OFFSET}"
        ));
    }
    Ok(n)
}

fn parse_f32_finite(tok: &str, key: &str, line_no: usize) -> Result<f32, String> {
    let v: f32 = tok
        .parse()
        .map_err(|_| format!("line {line_no}: invalid float in {key}: {tok:?}"))?;
    if !v.is_finite() {
        return Err(format!("line {line_no}: non-finite float in {key}"));
    }
    Ok(v)
}

fn parse_unit_ratio(val: &str, key: &str, line_no: usize) -> Result<f32, String> {
    let v = parse_f32_finite(val, key, line_no)?;
    if !(0.0..=1.0).contains(&v) {
        return Err(format!("line {line_no}: {key} must be in [0, 1]"));
    }
    Ok(v)
}

fn parse_positive_f32(val: &str, key: &str, line_no: usize) -> Result<f32, String> {
    let v = parse_f32_finite(val, key, line_no)?;
    if v <= 0.0 {
        return Err(format!("line {line_no}: {key} must be > 0"));
    }
    Ok(v)
}

fn parse_pair(val: &str, key: &str, line_no: usize) -> Result<(f32, f32), String> {
    let parts: Vec<&str> = val.split_whitespace().collect();
    if parts.len() != 2 {
        return Err(format!("line {line_no}: {key} expects 2 numbers"));
    }
    Ok((
        parse_f32_finite(parts[0], key, line_no)?,
        parse_f32_finite(parts[1], key, line_no)?,
    ))
}

fn parse_triple_nonneg(val: &str, key: &str, line_no: usize) -> Result<(f32, f32, f32), String> {
    let parts: Vec<&str> = val.split_whitespace().collect();
    if parts.len() != 3 {
        return Err(format!("line {line_no}: {key} expects 3 numbers"));
    }
    let a = parse_f32_finite(parts[0], key, line_no)?;
    let b = parse_f32_finite(parts[1], key, line_no)?;
    let c = parse_f32_finite(parts[2], key, line_no)?;
    if a < 0.0 || b < 0.0 || c < 0.0 {
        return Err(format!("line {line_no}: {key} values must be >= 0"));
    }
    Ok((a, b, c))
}

fn parse_quad(val: &str, key: &str, line_no: usize) -> Result<[f32; 4], String> {
    let parts: Vec<&str> = val.split_whitespace().collect();
    if parts.len() != 4 {
        return Err(format!("line {line_no}: {key} expects 4 numbers"));
    }
    Ok([
        parse_f32_finite(parts[0], key, line_no)?,
        parse_f32_finite(parts[1], key, line_no)?,
        parse_f32_finite(parts[2], key, line_no)?,
        parse_f32_finite(parts[3], key, line_no)?,
    ])
}

fn parse_backlight_path(val: &str, line_no: usize) -> Result<PathBuf, String> {
    if val.split_whitespace().count() != 1 {
        return Err(format!("line {line_no}: invalid backlight path {val:?}"));
    }
    let path = Path::new(val);
    let prefix = Path::new("/sys/class/backlight");
    let rel = path
        .strip_prefix(prefix)
        .map_err(|_| format!("line {line_no}: backlight must live under /sys/class/backlight/"))?;
    let mut comps = rel.components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(name)), None) if !name.is_empty() => Ok(prefix.join(name)),
        _ => Err(format!(
            "line {line_no}: backlight must be a single device entry under /sys/class/backlight/"
        )),
    }
}

/// Smooths a raw light reading and publishes only on a noticeable change after
/// a hold and cooldown, so transient reflections or 5-10 Hz noise never flicker
/// the backlight.
///
/// Filtering is asymmetric: brightening uses a brief 0.5 s hold (0.28 blend,
/// 0.8 s cooldown, 0.20 hysteresis) to reject single-frame specular spikes,
/// while dimming uses a 2.0 s hold (0.18 blend, 0.30 hysteresis) so brief hand
/// occlusion never plunges brightness yet real room darkening settles smoothly.
#[derive(Default)]
pub struct RawLightFilter {
    pub(crate) smoothed: Option<f32>,
    pub(crate) startup_sample: Option<f32>,
    pub(crate) published: f32,
    published_at: u64,
    /// When a bright-enough reading first became a brighten candidate, in ns.
    up_pending_since: Option<u64>,
    /// When a dark-enough reading first became a dim candidate, in ns.
    pub(crate) dim_pending_since: Option<u64>,
}

impl RawLightFilter {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Feeds a raw Clear channel count using the default 0.25x scale.
    #[cfg(test)]
    pub fn feed(&mut self, clear: f32, ns: u64) -> Option<f32> {
        self.feed_lux(clear * DEFAULT_CLEAR_SCALE, ns)
    }

    pub fn feed_lux(&mut self, lux: f32, ns: u64) -> Option<f32> {
        if !lux.is_finite() || lux < 0.0 {
            return None;
        }
        let Some(prev) = self.smoothed else {
            let initial = match self.startup_sample.take() {
                Some(first) => first.min(lux),
                None if lux > STARTUP_CONFIRM_THRESHOLD_LUX => {
                    self.startup_sample = Some(lux);
                    return None;
                }
                None => lux,
            };
            self.smoothed = Some(initial);
            self.published = initial;
            self.published_at = ns;
            self.up_pending_since = None;
            self.dim_pending_since = None;
            return Some(initial);
        };

        // Upward: responsive brightening with a 0.5 s confirmation hold to
        // reject momentary reflections or sensor spikes.
        if lux >= self.published {
            self.dim_pending_since = None;
            let alpha_up = 0.28;
            let up_hold = 500_000_000;
            let cooldown_up = 800_000_000;
            let delta_up = 0.20;
            let smoothed = prev * (1.0 - alpha_up) + lux * alpha_up;
            if !smoothed.is_finite() {
                return None;
            }
            self.smoothed = Some(smoothed);
            let delta = ((smoothed + 1.0).ln() - (self.published + 1.0).ln()).abs();
            if smoothed >= self.published && delta >= delta_up {
                let pending = *self.up_pending_since.get_or_insert(ns);
                if ns.saturating_sub(pending) >= up_hold
                    && ns.saturating_sub(self.published_at) >= cooldown_up
                {
                    self.published = smoothed;
                    self.published_at = ns;
                    self.up_pending_since = None;
                    return Some(smoothed);
                }
            } else {
                self.up_pending_since = None;
            }
            return None;
        }

        // Downward: gentle smoothing and a 2 s hold so brief hand occlusion
        // cannot dim the screen while real darkening settles promptly.
        self.up_pending_since = None;
        let alpha_down = 0.18;
        let delta_down = 0.30;
        let dim_hold = 2_000_000_000;
        let dim_gap = 1_500_000_000;
        let smoothed = prev * (1.0 - alpha_down) + lux * alpha_down;
        if !smoothed.is_finite() {
            return None;
        }
        self.smoothed = Some(smoothed);
        let delta = ((smoothed + 1.0).ln() - (self.published + 1.0).ln()).abs();
        if smoothed < self.published && delta >= delta_down {
            let pending = *self.dim_pending_since.get_or_insert(ns);
            if ns.saturating_sub(pending) >= dim_hold
                && ns.saturating_sub(self.published_at) >= dim_gap
            {
                // One downward publish drops at most 40 % of what was
                // published: a real dark room fades down in gentle steps.
                let published = smoothed.max(self.published * 0.60);
                self.published = published;
                self.published_at = ns;
                self.dim_pending_since = None;
                return Some(published);
            }
        } else {
            self.dim_pending_since = None;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ssc::AttrValue;

    const SAMPLE_DUAL_CONFIG: &str = "\
# Dual ambient light config
front_data_type ambient_light_raw
front_offset 0
front_lo_ir 0.07463 -0.059065 -0.041076 -0.053525
front_hi_ir 0.030981 -0.023619 -0.007664 -0.004049
front_ir_threshold 0.1

back_vendor acme
back_name Rear Light Strm
back_offset 4
back_lo_ir 0.11862 -0.0999386 -0.076289 -0.0967038
back_hi_ir 0.0339346 -0.0253902 -0.0019125 -0.0164973
back_ir_threshold 0.1

backlight /sys/class/backlight/panel0
leakage 2.0 62.0 10.0

open_back_scale 5.0 0.25
open_back_scale 80.0 0.75
open_back_scale 500.0 0.90

curve 0.0 0.32
curve 100.0 129.56
curve 64000.0 10000.00
";

    #[test]
    fn parses_dual_sensor_config_and_evaluates_models() {
        let cfg = LightConfig::parse(SAMPLE_DUAL_CONFIG).unwrap();
        assert_eq!(cfg.front_data_type, "ambient_light_raw");
        assert_eq!(cfg.front.offset, 0);
        let back = cfg.back.as_ref().unwrap();
        assert_eq!(back.vendor.as_deref(), Some("acme"));
        assert_eq!(back.name, "Rear Light Strm");
        assert_eq!(back.crgb.offset, 4);

        let attrs_ok = Attributes(vec![
            (attr::VENDOR, vec![AttrValue::Str("Acme".into())]),
            (
                attr::NAME,
                vec![AttrValue::Str("Sensor Rear Light Strm".into())],
            ),
        ]);
        assert!(back.matches(&attrs_ok));
        let attrs_wrong_vendor = Attributes(vec![
            (attr::VENDOR, vec![AttrValue::Str("ams".into())]),
            (
                attr::NAME,
                vec![AttrValue::Str("Rear Light Strm".into())],
            ),
        ]);
        assert!(!back.matches(&attrs_wrong_vendor));

        let indoor = back.crgb.crgb_to_lux(694.25, 333.0, 232.25, 139.0).unwrap();
        assert!((indoor - 17.9).abs() < 0.05, "{indoor}");
        let strong = back.crgb.crgb_to_lux(1000.0, 100.0, 100.0, 100.0).unwrap();
        assert!((strong - 29.55).abs() < 0.05, "{strong}");
        let hi_ir = back.crgb.crgb_to_lux(300.0, 400.0, 0.0, 0.0).unwrap();
        assert!((hi_ir - 0.0243).abs() < 0.001, "{hi_ir}");
        assert_eq!(back.crgb.crgb_to_lux(0.0, 100.0, 0.0, 0.0), Some(0.0));
        assert_eq!(back.crgb.crgb_to_lux(-1.0, 0.0, 0.0, 0.0), None);
        assert_eq!(back.crgb.crgb_to_lux(f32::NAN, 1.0, 1.0, 1.0), None);
        assert_eq!(back.crgb.crgb_to_lux(1.0, f32::INFINITY, 1.0, 1.0), None);

        // Dark counts never cross-read other channel offsets.
        let front_dark = [0.0f32, 0.0, 0.0, 0.0, 99_999.0, 100.0, 100.0, 100.0];
        assert_eq!(cfg.front.lux_from_samples(&front_dark), Some(0.0));
        let back_dark = [99_999.0f32, 100.0, 100.0, 100.0, 0.0, 0.0, 0.0, 0.0];
        assert_eq!(back.crgb.lux_from_samples(&back_dark), Some(0.0));

        // Open rear scaling matches piecewise-linear ramp.
        assert!((cfg.open_back_effective_lux(0.0) - 0.0).abs() < 0.001);
        assert!((cfg.open_back_effective_lux(4.0) - 1.0).abs() < 0.001);
        assert!((cfg.open_back_effective_lux(80.0) - 60.0).abs() < 0.01);
        assert!((cfg.open_back_effective_lux(500.0) - 450.0).abs() < 0.01);
        assert!((cfg.open_back_effective_lux(20_000.0) - 18_000.0).abs() < 0.1);
        assert_eq!(cfg.open_back_effective_lux(-5.0), 0.0);
        assert_eq!(cfg.open_back_effective_lux(f32::NAN), 0.0);

        // Leakage quadratic scaling.
        let leak = cfg.leakage.as_ref().unwrap();
        let min_leak = leak.leakage_lux(Some(1627.0 / 16383.0));
        assert!(min_leak > 2.0 && min_leak < 3.0, "{min_leak}");
        let mid_leak = leak.leakage_lux(Some(8688.0 / 16383.0));
        assert!(mid_leak > 18.5 && mid_leak < 21.0, "{mid_leak}");
        assert!((leak.leakage_lux(Some(1.0)) - 64.0).abs() < 0.01);
        assert_eq!(leak.leakage_lux(None), 10.0);

        // Curve mapping.
        assert!((cfg.map_lux(0.0) - 0.32).abs() < 0.01);
        assert!((cfg.map_lux(100.0) - 129.56).abs() < 0.01);
        assert!((cfg.map_lux(64_000.0) - 10_000.0).abs() < 0.01);
        assert_eq!(cfg.map_lux(100_000.0), 10_000.0);
    }

    #[test]
    fn parses_single_sensor_config_without_back_or_curve() {
        let single = "\
front_data_type ambient_light_raw
front_lo_ir 0.1 0.0 0.0 0.0
front_hi_ir 0.05 0.0 0.0 0.0
";
        let cfg = LightConfig::parse(single).unwrap();
        assert!(cfg.back.is_none());
        assert!(cfg.leakage.is_none());
        assert!(cfg.curve.is_empty());
        assert_eq!(cfg.map_lux(42.5), 42.5);
        assert_eq!(cfg.effective_front_lux(42.5), 42.5);
    }

    #[test]
    fn rejects_malformed_or_unsafe_configs() {
        let base = "\
front_data_type ambient_light_raw
front_lo_ir 0.1 0 0 0
front_hi_ir 0.05 0 0 0
";
        assert!(LightConfig::parse("").is_err());
        assert!(LightConfig::parse("front_data_type ambient_light\nfront_lo_ir 1 0 0 0\nfront_hi_ir 1 0 0 0\n").is_err());
        assert!(LightConfig::parse(&format!("{base}unknown_key 1\n")).is_err());
        assert!(LightConfig::parse(&format!("{base}front_offset 999\n")).is_err());
        assert!(LightConfig::parse(&format!("{base}front_ir_threshold 1.5\n")).is_err());
        assert!(LightConfig::parse(&format!("{base}front_lo_ir 1 0 0 0\n")).is_err());
        assert!(LightConfig::parse(&format!("{base}back_name Rear\n")).is_err());
        assert!(LightConfig::parse(&format!("{base}open_back_scale 10 0.5\n")).is_err());
        assert!(LightConfig::parse(&format!("{base}backlight /etc/passwd\nleakage 1 2 3\n")).is_err());
        assert!(LightConfig::parse(&format!("{base}backlight /sys/class/backlight/../power\nleakage 1 2 3\n")).is_err());
        assert!(LightConfig::parse(&format!("{base}backlight /sys/class/backlight/a/b\nleakage 1 2 3\n")).is_err());
        assert!(LightConfig::parse(&format!("{base}backlight /sys/class/backlight/panel0\n")).is_err());
        assert!(LightConfig::parse(&format!("{base}leakage -1 2 3\n")).is_err());
        assert!(LightConfig::parse(&format!("{base}curve 0 1\n")).is_err());
        assert!(LightConfig::parse(&format!("{base}curve 10 1\ncurve 10 2\n")).is_err());
        assert!(LightConfig::parse(&format!("{base}front_lo_ir NaN 0 0 0\n")).is_err());
        assert!(LightConfig::parse("front_data_type accel\nfront_lo_ir 1 0 0 0\nfront_hi_ir 1 0 0 0\n").is_err());
        assert!(LightConfig::parse("front_data_type wise_rgb\nfront_lo_ir 1 0 0 0\nfront_hi_ir 1 0 0 0\n").is_err());
        assert!(LightConfig::parse("front_data_type color\nfront_lo_ir 1 0 0 0\nfront_hi_ir 1 0 0 0\n").is_err());
        assert!(LightConfig::parse("front_data_type bad/type\nfront_lo_ir 1 0 0 0\nfront_hi_ir 1 0 0 0\n").is_err());
        assert!(LightConfig::parse(&format!("{base}leakage 3.4e38 3.4e38 10\n")).is_err());
        assert!(LightConfig::parse(&format!(
            "{base}back_data_type accel\nback_name Rear\nback_lo_ir 1 0 0 0\nback_hi_ir 1 0 0 0\n"
        ))
        .is_err());
        let with_back_dt = LightConfig::parse(&format!(
            "{base}back_data_type rear_als\nback_name Rear\nback_lo_ir 1 0 0 0\nback_hi_ir 1 0 0 0\n"
        ))
        .unwrap();
        assert_eq!(
            with_back_dt.back.as_ref().unwrap().data_type.as_deref(),
            Some("rear_als")
        );
    }

    #[test]
    fn load_from_returns_none_for_missing_oversized_or_invalid_file() {
        let dir = std::env::temp_dir().join(format!("steinerd-light-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        assert!(LightConfig::load_from(&dir.join("missing")).is_none());

        let valid = dir.join("valid");
        fs::write(&valid, SAMPLE_DUAL_CONFIG).unwrap();
        assert!(LightConfig::load_from(&valid).is_some());

        let bad = dir.join("bad");
        fs::write(&bad, "unknown 1\n").unwrap();
        assert!(LightConfig::load_from(&bad).is_none());

        let huge = dir.join("huge");
        fs::write(&huge, vec![b'#'; (MAX_CONFIG_BYTES + 10) as usize]).unwrap();
        assert!(LightConfig::load_from(&huge).is_none());

        // Backlight ratio file reader test.
        let bl = dir.join("bl");
        fs::create_dir_all(&bl).unwrap();
        fs::write(bl.join("brightness"), "8688\n").unwrap();
        fs::write(bl.join("max_brightness"), "16383\n").unwrap();
        assert_eq!(read_backlight_ratio_at(&bl), Some(8688.0 / 16383.0));
        assert_eq!(parse_backlight_ratio("20000", "16383"), Some(1.0));
        assert_eq!(parse_backlight_ratio("-5", "16383"), Some(0.0));
        assert_eq!(parse_backlight_ratio("100", "0"), None);
        assert_eq!(parse_backlight_ratio("bad", "16383"), None);

        let _ = fs::remove_dir_all(&dir);
    }
}
