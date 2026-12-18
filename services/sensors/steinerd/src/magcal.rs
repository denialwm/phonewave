//! The magnetometer's hard-iron bias, for cores whose `mag_cal` never
//! learns it. The Pixel 5a's core reports one empty `mag_cal` event and
//! nothing after, however the phone is turned: stock Android calibrated in
//! its own sensor HAL. Turned through enough directions, the raw readings
//! lie on a sphere whose radius is the Earth's field and whose centre is
//! the phone's own magnetisation; this fits that sphere.

/// Readings closer than this, in µT, to the last one kept add nothing.
const APART: f32 = 3.0;
/// The readings the fit keeps, the newest.
const KEEP: usize = 400;
/// Fewer readings than this do not fit.
const ENOUGH: usize = 60;
/// A fit runs after this many new readings.
const EVERY: usize = 20;
/// The Earth's field is 22 to 67 µT at the surface; a sphere well outside
/// that is a magnet or a bad fit, not it.
const RADIUS: std::ops::RangeInclusive<f32> = 20.0..=70.0;
/// A saved bias is written again only once a fit moves this far, in µT.
pub const MOVED: f32 = 1.0;

/// A fitted bias, in the core's axes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bias {
    pub centre: [f32; 3],
    pub radius: f32,
    /// How well the readings fit the sphere, 1 to 3, as `mag_cal` reports.
    pub accuracy: u8,
}

/// Why a fit gave no bias.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Miss {
    /// Too few readings are left near one sphere.
    Scattered,
    /// The sphere's radius is not the Earth's field.
    NotEarth,
    /// The readings stay on one side: the phone has not turned enough.
    OneSide,
    /// The readings lie too far off the sphere.
    Rough,
}

#[derive(Default)]
pub struct HardIron {
    kept: Vec<[f32; 3]>,
    fresh: usize,
}

impl HardIron {
    /// Takes one raw reading, in the core's axes. A new bias comes back
    /// when a fit runs and the readings cover the sphere well enough.
    pub fn feed(&mut self, m: [f32; 3]) -> Option<Result<Bias, Miss>> {
        if self.kept.last().is_some_and(|l| dist(*l, m) < APART) {
            return None;
        }
        if self.kept.len() == KEEP {
            self.kept.remove(0);
        }
        self.kept.push(m);
        self.fresh += 1;
        if self.kept.len() < ENOUGH || self.fresh < EVERY {
            return None;
        }
        self.fresh = 0;
        Some(fit(&self.kept))
    }
}

/// Fits a sphere to `readings`, and again without those far off it (a
/// radio burst, a magnet passing) until none are; a miss when it is not
/// the Earth's field, or the readings do not go round it.
pub fn fit(readings: &[[f32; 3]]) -> Result<Bias, Miss> {
    let mut used: Vec<[f64; 3]> = readings
        .iter()
        .map(|m| [f64::from(m[0]), f64::from(m[1]), f64::from(m[2])])
        .collect();
    // Least squares leans hard on a wild reading, so the first centre is
    // each axis's median, and the first trim is against that.
    let mut centre = [0, 1, 2].map(|k| {
        let mut v: Vec<f64> = used.iter().map(|m| m[k]).collect();
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    });
    let mut radius = {
        let mut d: Vec<f64> = used.iter().map(|m| norm(sub(*m, centre))).collect();
        d.sort_by(f64::total_cmp);
        d[d.len() / 2]
    };
    let mut spread = f64::MAX;
    for pass in 0..8 {
        // Off by more than three of the median's deviations: the median,
        // unlike the mean, a few wild readings do not move.
        let mut off: Vec<f64> = used
            .iter()
            .map(|m| (norm(sub(*m, centre)) - radius).abs())
            .collect();
        off.sort_by(f64::total_cmp);
        let limit = (3.0 * 1.4826 * off[off.len() / 2]).max(1.0);
        let before = used.len();
        used.retain(|m| (norm(sub(*m, centre)) - radius).abs() < limit);
        if used.len() < ENOUGH {
            return Err(Miss::Scattered);
        }
        (centre, radius, spread) = sphere(&used).ok_or(Miss::Scattered)?;
        // Done once a trim against a least-squares sphere drops nothing.
        if pass > 0 && used.len() == before {
            break;
        }
    }
    let r = radius as f32;
    if !RADIUS.contains(&r) {
        return Err(Miss::NotEarth);
    }
    if !covers(&used, centre, radius) {
        return Err(Miss::OneSide);
    }
    let accuracy = match spread / radius {
        s if s < 0.04 => 3,
        s if s < 0.08 => 2,
        s if s < 0.15 => 1,
        _ => return Err(Miss::Rough),
    };
    Ok(Bias {
        centre: centre.map(|c| c as f32),
        radius: r,
        accuracy,
    })
}

/// Whether the readings go round the sphere: across each axis they span
/// most of it, and they do not bunch on one side.
fn covers(used: &[[f64; 3]], centre: [f64; 3], radius: f64) -> bool {
    let n = used.len() as f64;
    let mut mean = [0.0; 3];
    let mut lo = [f64::MAX; 3];
    let mut hi = [f64::MIN; 3];
    for m in used {
        let u = sub(*m, centre).map(|v| v / radius);
        for k in 0..3 {
            mean[k] += u[k] / n;
            lo[k] = lo[k].min(u[k]);
            hi[k] = hi[k].max(u[k]);
        }
    }
    norm(mean) < 0.7 && (0..3).all(|k| hi[k] - lo[k] > 1.2)
}

/// The least-squares sphere through the readings: its centre, radius and
/// the readings' RMS distance from it.
fn sphere(m: &[[f64; 3]]) -> Option<([f64; 3], f64, f64)> {
    // |m - c|² = r² is linear in (c, r² - |c|²): 2 m·c + d = |m|².
    let mut a = [[0.0f64; 5]; 4];
    for p in m {
        let row = [2.0 * p[0], 2.0 * p[1], 2.0 * p[2], 1.0];
        let rhs = p[0] * p[0] + p[1] * p[1] + p[2] * p[2];
        for i in 0..4 {
            for j in 0..4 {
                a[i][j] += row[i] * row[j];
            }
            a[i][4] += row[i] * rhs;
        }
    }
    for i in 0..4 {
        let pivot = (i..4).max_by(|&x, &y| a[x][i].abs().total_cmp(&a[y][i].abs()))?;
        a.swap(i, pivot);
        if a[i][i].abs() < 1e-9 {
            return None;
        }
        for r in 0..4 {
            if r != i {
                let f = a[r][i] / a[i][i];
                let pivot_row = a[i];
                for (k, v) in a[r].iter_mut().enumerate().skip(i) {
                    *v -= f * pivot_row[k];
                }
            }
        }
    }
    let x: Vec<f64> = (0..4).map(|i| a[i][4] / a[i][i]).collect();
    let centre = [x[0], x[1], x[2]];
    let r2 = x[3] + centre[0] * centre[0] + centre[1] * centre[1] + centre[2] * centre[2];
    if r2 <= 0.0 {
        return None;
    }
    let radius = r2.sqrt();
    let rms = (m
        .iter()
        .map(|p| (norm(sub(*p, centre)) - radius).powi(2))
        .sum::<f64>()
        / m.len() as f64)
        .sqrt();
    Some((centre, radius, rms))
}

/// Where the fitted bias is kept between runs: the service's state
/// directory, when it has one.
fn stored() -> Option<std::path::PathBuf> {
    let dir = std::env::var_os("STATE_DIRECTORY")?;
    Some(std::path::Path::new(&dir).join("mag-bias"))
}

/// The bias a past run fitted.
pub fn load() -> Option<[f32; 3]> {
    let text = std::fs::read_to_string(stored()?).ok()?;
    let v: Vec<f32> = text
        .split_whitespace()
        .filter_map(|w| w.parse().ok())
        .collect();
    match v[..] {
        [x, y, z] if v.iter().all(|c| c.is_finite() && c.abs() < 2000.0) => Some([x, y, z]),
        _ => None,
    }
}

/// Keeps a well-fitted bias for the next run; a failure only costs the
/// next run its head start.
pub fn save(b: [f32; 3]) {
    if let Some(path) = stored() {
        let _ = std::fs::write(path, format!("{} {} {}\n", b[0], b[1], b[2]));
    }
}

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn norm(v: [f64; 3]) -> f64 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

/// How far apart two readings or centres are, in µT.
pub fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Readings round a sphere: `n` directions spread over it.
    fn round(centre: [f32; 3], radius: f32, n: usize) -> Vec<[f32; 3]> {
        let golden = std::f32::consts::PI * (3.0 - 5f32.sqrt());
        (0..n)
            .map(|i| {
                let z = 1.0 - 2.0 * (i as f32 + 0.5) / n as f32;
                let r = (1.0 - z * z).sqrt();
                let a = golden * i as f32;
                [
                    centre[0] + radius * r * a.cos(),
                    centre[1] + radius * r * a.sin(),
                    centre[2] + radius * z,
                ]
            })
            .collect()
    }

    fn close(a: f32, b: f32, tol: f32) -> bool {
        (a - b).abs() <= tol
    }

    #[test]
    fn finds_the_centre_of_a_turned_phone() {
        let b = fit(&round([-33.4, 14.8, 60.5], 58.0, 200)).expect("a fit");
        assert!(close(b.centre[0], -33.4, 0.1) && close(b.centre[1], 14.8, 0.1));
        assert!(close(b.centre[2], 60.5, 0.1) && close(b.radius, 58.0, 0.1));
        assert_eq!(b.accuracy, 3);
    }

    #[test]
    fn calibrates_a_phone_turned_by_hand() {
        const BARBET: &[[f32; 3]] = include!("testdata/barbet-turned.rs");
        let b = fit(BARBET).expect("a fit");
        // The fit offline: centre (-33.1, -17.8, 35.1), radius 61.2 µT.
        assert!(close(b.centre[0], -33.1, 2.0), "{b:?}");
        assert!(close(b.centre[1], -17.8, 2.0), "{b:?}");
        assert!(close(b.centre[2], 35.1, 2.0), "{b:?}");
        assert!(close(b.radius, 61.2, 2.0) && b.accuracy >= 2, "{b:?}");
    }

    #[test]
    fn a_burst_does_not_move_it() {
        let mut m = round([10.0, -5.0, 40.0], 50.0, 200);
        for r in m.iter_mut().step_by(15) {
            r[0] += 120.0;
        }
        let b = fit(&m).expect("a fit");
        assert!(close(b.centre[0], 10.0, 0.5) && close(b.centre[2], 40.0, 0.5));
    }

    #[test]
    fn a_still_phone_is_no_calibration() {
        // One side of the sphere only: a phone that barely turned.
        let m: Vec<_> = round([0.0; 3], 50.0, 400)
            .into_iter()
            .filter(|r| r[2] > 35.0)
            .collect();
        assert_eq!(fit(&m), Err(Miss::OneSide));
    }

    #[test]
    fn not_the_earths_field_is_no_calibration() {
        assert_eq!(fit(&round([0.0; 3], 300.0, 200)), Err(Miss::NotEarth));
    }

    #[test]
    fn feeding_fits_once_enough_has_come() {
        let mut h = HardIron::default();
        let got = round([5.0, 5.0, 5.0], 45.0, 200)
            .into_iter()
            .filter_map(|m| h.feed(m)?.ok())
            .last()
            .expect("a fit");
        assert!(close(got.centre[1], 5.0, 0.1));
    }
}
