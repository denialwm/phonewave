//! Linux IIO sensor backend for devices whose sensors sit directly on AP buses.
//!
//! Discovers accelerometer, gyroscope, magnetometer, ambient light and
//! proximity devices under `/sys/bus/iio/devices` and reads only the sensors
//! currently claimed by D-Bus clients.

use std::fs;
use std::path::{Path, PathBuf};

const IIO_ROOT: &str = "/sys/bus/iio/devices";
const DEFAULT_NEAR_LEVEL: i64 = 80;

/// 3x3 mounting matrix converting chip axes to device axes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MountMatrix([[f64; 3]; 3]);

impl Default for MountMatrix {
    fn default() -> Self {
        Self([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]])
    }
}

impl MountMatrix {
    pub fn parse(text: &str) -> Option<Self> {
        let mut rows = [[0.0; 3]; 3];
        let mut row_iter = text.trim().split(';');
        for row in &mut rows {
            let line = row_iter.next()?;
            let mut cols = line.split(',');
            for cell in row.iter_mut() {
                *cell = cols.next()?.trim().parse::<f64>().ok()?;
            }
            if cols.next().is_some() {
                return None;
            }
        }
        if row_iter.next().is_some() {
            return None;
        }
        Some(Self(rows))
    }

    pub fn apply(self, v: (f64, f64, f64)) -> (f64, f64, f64) {
        let m = self.0;
        (
            m[0][0] * v.0 + m[0][1] * v.1 + m[0][2] * v.2,
            m[1][0] * v.0 + m[1][1] * v.1 + m[1][2] * v.2,
            m[2][0] * v.0 + m[2][1] * v.1 + m[2][2] * v.2,
        )
    }
}

#[derive(Clone, Debug)]
struct Axis3 {
    dir: PathBuf,
    prefix: &'static str,
    scales: [f64; 3],
    mount: MountMatrix,
}

impl Axis3 {
    fn open(dir: &Path, prefix: &'static str) -> Option<Self> {
        let x = dir.join(format!("in_{prefix}_x_raw"));
        let y = dir.join(format!("in_{prefix}_y_raw"));
        let z = dir.join(format!("in_{prefix}_z_raw"));
        if !x.is_file() || !y.is_file() || !z.is_file() {
            return None;
        }
        let shared = read_f64(&dir.join(format!("in_{prefix}_scale"))).unwrap_or(1.0);
        let scales = [
            read_f64(&dir.join(format!("in_{prefix}_x_scale"))).unwrap_or(shared),
            read_f64(&dir.join(format!("in_{prefix}_y_scale"))).unwrap_or(shared),
            read_f64(&dir.join(format!("in_{prefix}_z_scale"))).unwrap_or(shared),
        ];
        let mount = fs::read_to_string(dir.join(format!("in_{prefix}_mount_matrix")))
            .or_else(|_| fs::read_to_string(dir.join("in_mount_matrix")))
            .or_else(|_| fs::read_to_string(dir.join("mount_matrix")))
            .ok()
            .and_then(|s| MountMatrix::parse(&s))
            .unwrap_or_default();
        Some(Self {
            dir: dir.to_path_buf(),
            prefix,
            scales,
            mount,
        })
    }

    fn read(&self) -> Option<(f64, f64, f64)> {
        let x = read_f64(&self.dir.join(format!("in_{}_x_raw", self.prefix)))? * self.scales[0];
        let y = read_f64(&self.dir.join(format!("in_{}_y_raw", self.prefix)))? * self.scales[1];
        let z = read_f64(&self.dir.join(format!("in_{}_z_raw", self.prefix)))? * self.scales[2];
        Some(self.mount.apply((x, y, z)))
    }
}

#[derive(Clone, Debug)]
struct LightSensor {
    input: Option<PathBuf>,
    raw: Option<PathBuf>,
    scale: f64,
}

impl LightSensor {
    fn open(dir: &Path) -> Option<Self> {
        let input = dir.join("in_illuminance_input");
        if input.is_file() {
            return Some(Self {
                input: Some(input),
                raw: None,
                scale: 1.0,
            });
        }
        let raw = dir.join("in_illuminance_raw");
        if raw.is_file() {
            let scale = read_f64(&dir.join("in_illuminance_scale")).unwrap_or(1.0);
            return Some(Self {
                input: None,
                raw: Some(raw),
                scale,
            });
        }
        None
    }

    fn read(&self) -> Option<f64> {
        if let Some(p) = &self.input {
            read_f64(p)
        } else if let Some(p) = &self.raw {
            read_f64(p).map(|v| v * self.scale)
        } else {
            None
        }
    }
}

#[derive(Clone, Debug)]
struct ProximitySensor {
    raw: PathBuf,
    near_level: i64,
}

impl ProximitySensor {
    fn open(dir: &Path) -> Option<Self> {
        let raw = dir.join("in_proximity_raw");
        if !raw.is_file() {
            return None;
        }
        let near_level =
            read_i64(&dir.join("in_proximity_nearlevel")).unwrap_or(DEFAULT_NEAR_LEVEL);
        Some(Self { raw, near_level })
    }

    fn read_near(&self) -> Option<bool> {
        read_i64(&self.raw).map(|v| v >= self.near_level)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Sensors {
    accel: Option<Axis3>,
    gyro: Option<Axis3>,
    mag: Option<Axis3>,
    light: Option<LightSensor>,
    proximity: Option<ProximitySensor>,
}

impl Sensors {
    /// Scans `/sys/bus/iio/devices` for supported motion, light and proximity
    /// sensors.
    pub fn discover() -> Self {
        Self::discover_in(Path::new(IIO_ROOT))
    }

    pub fn discover_in(root: &Path) -> Self {
        let mut out = Self::default();
        let Ok(entries) = fs::read_dir(root) else {
            return out;
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("iio:device"))
            })
            .collect();
        paths.sort();

        for dir in paths {
            let name = fs::read_to_string(dir.join("name"))
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|_| "?".into());
            if out.accel.is_none()
                && let Some(a) = Axis3::open(&dir, "accel")
            {
                eprintln!("steinerd: iio accel: {name} ({})", dir.display());
                out.accel = Some(a);
            }
            if out.gyro.is_none()
                && let Some(g) = Axis3::open(&dir, "anglvel")
            {
                eprintln!("steinerd: iio gyro: {name} ({})", dir.display());
                out.gyro = Some(g);
            }
            if out.mag.is_none()
                && let Some(m) = Axis3::open(&dir, "magn")
            {
                eprintln!("steinerd: iio mag: {name} ({})", dir.display());
                out.mag = Some(m);
            }
            if out.light.is_none()
                && let Some(l) = LightSensor::open(&dir)
            {
                eprintln!("steinerd: iio light: {name} ({})", dir.display());
                out.light = Some(l);
            }
            if out.proximity.is_none()
                && let Some(p) = ProximitySensor::open(&dir)
            {
                eprintln!(
                    "steinerd: iio proximity: {name} near>={} ({})",
                    p.near_level,
                    dir.display()
                );
                out.proximity = Some(p);
            }
        }
        out
    }

    pub fn is_empty(&self) -> bool {
        self.accel.is_none()
            && self.gyro.is_none()
            && self.mag.is_none()
            && self.light.is_none()
            && self.proximity.is_none()
    }

    pub fn has_accel(&self) -> bool {
        self.accel.is_some()
    }

    pub fn has_gyro(&self) -> bool {
        self.gyro.is_some()
    }

    pub fn has_compass(&self) -> bool {
        self.accel.is_some() && self.mag.is_some()
    }

    pub fn has_light(&self) -> bool {
        self.light.is_some()
    }

    pub fn has_proximity(&self) -> bool {
        self.proximity.is_some()
    }

    pub fn read_accel(&self) -> Option<(f64, f64, f64)> {
        self.accel.as_ref()?.read()
    }

    pub fn read_gyro(&self) -> Option<(f64, f64, f64)> {
        self.gyro.as_ref()?.read()
    }

    pub fn read_mag(&self) -> Option<(f64, f64, f64)> {
        self.mag.as_ref()?.read()
    }

    pub fn read_light(&self) -> Option<f64> {
        self.light.as_ref()?.read()
    }

    pub fn read_near(&self) -> Option<bool> {
        self.proximity.as_ref()?.read_near()
    }
}

/// Tilt-compensated magnetic heading in degrees clockwise from north, from
/// accelerometer reaction `a` (gravity up) and magnetic field `m`, both in
/// the screen's frame (x right, y top, z out of the screen).
pub fn tilt_heading(a: (f64, f64, f64), m: (f64, f64, f64)) -> Option<f64> {
    let a_len = (a.0 * a.0 + a.1 * a.1 + a.2 * a.2).sqrt();
    if a_len < 1.0 {
        return None;
    }
    let u = (a.0 / a_len, a.1 / a_len, a.2 / a_len);

    // East = normalize(m x u)
    let ex = m.1 * u.2 - m.2 * u.1;
    let ey = m.2 * u.0 - m.0 * u.2;
    let ez = m.0 * u.1 - m.1 * u.0;
    let e_len = (ex * ex + ey * ey + ez * ez).sqrt();
    if e_len < 1e-6 {
        return None;
    }
    let e = (ex / e_len, ey / e_len, ez / e_len);

    // North = u x East
    let n = (
        u.1 * e.2 - u.2 * e.1,
        u.2 * e.0 - u.0 * e.2,
        u.0 * e.1 - u.1 * e.0,
    );

    // Use top edge (+y) while flat-ish, back (-z) while upright, matching the
    // quaternion heading convention.
    let (east, north) = if u.2.abs() >= std::f64::consts::FRAC_1_SQRT_2 {
        (e.1, n.1)
    } else {
        (-e.2, -n.2)
    };
    Some(east.atan2(north).to_degrees().rem_euclid(360.0))
}

fn read_f64(path: &Path) -> Option<f64> {
    fs::read_to_string(path).ok()?.trim().parse::<f64>().ok()
}

fn read_i64(path: &Path) -> Option<i64> {
    fs::read_to_string(path).ok()?.trim().parse::<i64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        let d = (a - b).rem_euclid(360.0);
        d.min(360.0 - d) < 0.1
    }

    #[test]
    fn mount_matrix_parses_and_rotates() {
        let m = MountMatrix::parse("0, -1, 0; 1, 0, 0; 0, 0, 1").unwrap();
        assert_eq!(m.apply((1.0, 2.0, 3.0)), (-2.0, 1.0, 3.0));
        assert!(MountMatrix::parse("1, 0; 0, 1").is_none());
    }

    #[test]
    fn flat_compass_points_top_edge() {
        // Lying flat (u = +z), magnetic north along +y -> heading 0 deg.
        let h = tilt_heading((0.0, 0.0, 9.8), (0.0, 20.0, -40.0)).unwrap();
        assert!(close(h, 0.0), "{h}");
        // Turned 90 deg CCW (top edge points west, north is along +x) -> 270 deg.
        let h = tilt_heading((0.0, 0.0, 9.8), (20.0, 0.0, -40.0)).unwrap();
        assert!(close(h, 270.0), "{h}");
    }

    #[test]
    fn upright_compass_points_back() {
        // Upright (u = +y), back (-z) faces magnetic north -> heading 0 deg.
        let h = tilt_heading((0.0, 9.8, 0.0), (0.0, -40.0, -20.0)).unwrap();
        assert!(close(h, 0.0), "{h}");
    }
}
