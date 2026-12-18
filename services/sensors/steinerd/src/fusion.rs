//! The rotation vector for hubs that have none. The sensor cores that fuse
//! on the DSP publish `rotv`; the Pixel 5a's does not, and stock Android
//! fused the rotation vector in its own sensor HAL instead. This is that
//! fusion: a Mahony filter over the accelerometer, the gyroscope and the
//! magnetometer, whose hard-iron bias the core's `mag_cal` gives, or,
//! where that never learns it, steinerd's own fit (`magcal`).

/// The proportional gain, 1/s². Higher tracks turns faster and shakes more.
const KP: f32 = 1.0;
/// The integral gain, 1/s³, against a gyro bias the `gyro_cal` missed.
/// Small on purpose: it corrects over minutes, and a big one winds up and
/// swings the heading.
const KI: f32 = 0.001;

/// The heading of a rotation vector (x, y, z, w; the device's frame in the
/// world's, east, north, up), in degrees clockwise from north: where the
/// top edge points while the phone lies nearer flat, else where the back
/// points. Held as phones are, past 45 degrees from flat, both point the
/// same way, so the switch does not jump.
pub fn heading(x: f32, y: f32, z: f32, w: f32) -> f64 {
    let (x, y, z, w) = (f64::from(x), f64::from(y), f64::from(z), f64::from(w));
    // Columns of the rotation matrix: the device's y and z axes in the
    // world's east, north and up.
    let top = (2.0 * (x * y - z * w), 1.0 - 2.0 * (x * x + z * z));
    let back = (-2.0 * (x * z + y * w), -2.0 * (y * z - x * w));
    let screen_up = 1.0 - 2.0 * (x * x + y * y);
    let (east, north) = if screen_up.abs() >= std::f64::consts::FRAC_1_SQRT_2 {
        top
    } else {
        back
    };
    east.atan2(north).to_degrees().rem_euclid(360.0)
}

/// The device's frame in the world's, fused as the readings come.
#[derive(Default)]
pub struct Fusion {
    /// x, y, z, w.
    q: [f32; 4],
    /// The correction integral, against gyro drift.
    integral: [f32; 3],
    /// The magnetic field, as the filter has come to know it, in µT. The
    /// phone's own radios shove the reading aside in bursts; a reading far
    /// from this vector takes no part until the field is itself again, or
    /// has truly gone elsewhere.
    field: Option<[f32; 3]>,
    /// How many readings in a row the known field has refused.
    field_rejects: u32,
}

impl Fusion {
    pub fn new() -> Self {
        // Facing north, lying flat.
        Self {
            q: [0.0, 0.0, 0.0, 1.0],
            integral: [0.0; 3],
            field: None,
            field_rejects: 0,
        }
    }

    /// The fused rotation vector.
    pub fn quaternion(&self) -> (f32, f32, f32, f32) {
        (self.q[0], self.q[1], self.q[2], self.q[3])
    }

    /// One step. The gyroscope in rad/s, the accelerometer in m/s², the
    /// magnetometer in µT, all in the screen's frame; `dt` in seconds since
    /// the last step. A reading of zeros takes no part: the accelerometer
    /// says nothing in free fall, the magnetometer nothing while it
    /// recalibrates.
    pub fn update(&mut self, gyro: [f32; 3], accel: [f32; 3], mag: [f32; 3], dt: f32) {
        if dt <= 0.0 || dt > 0.5 {
            return;
        }
        let [x, y, z, w] = self.q;
        // The world field, east, north and down, as this quaternion reads
        // the measurement. Its horizontal size and its dip describe the
        // field; the field itself carries no east, so the reference points
        // due north.
        let h = rot(&self.q, mag);
        let (bx, bz) = (h[0].hypot(h[1]), h[2]);
        let reference = inv_rot(&self.q, [0.0, bx, bz]);
        // The directions the accelerometer and the magnetometer expect,
        // against what they read.
        let up = [
            2.0 * (x * z - y * w),
            2.0 * (y * z + x * w),
            w * w - x * x - y * y + z * z,
        ];
        let mut error = [0.0; 3];
        if let Some(a) = unit(accel) {
            for (i, e) in cross(a, up).into_iter().enumerate() {
                error[i] += e;
            }
        }
        if let Some(m) = unit(mag)
            && bx > 0.0
        {
            let weight = self.trust(mag);
            for (i, e) in cross(m, reference).into_iter().enumerate() {
                error[i] += weight * e;
            }
        }
        for (i, e) in error.into_iter().enumerate() {
            self.integral[i] += KI * e * dt;
        }
        let omega = [
            gyro[0] + KP * error[0] + self.integral[0],
            gyro[1] + KP * error[1] + self.integral[1],
            gyro[2] + KP * error[2] + self.integral[2],
        ];
        // q += q x omega/2 * dt, then back to unit size. The gyro reads in
        // the device's frame, so the rate multiplies from the right.
        let (nx, ny, nz, nw) = (
            x + 0.5 * dt * (w * omega[0] + y * omega[2] - z * omega[1]),
            y + 0.5 * dt * (w * omega[1] + z * omega[0] - x * omega[2]),
            z + 0.5 * dt * (w * omega[2] + x * omega[1] - y * omega[0]),
            w - 0.5 * dt * (x * omega[0] + y * omega[1] + z * omega[2]),
        );
        let size = (nx * nx + ny * ny + nz * nz + nw * nw).sqrt();
        if size > 0.0 {
            self.q = [nx / size, ny / size, nz / size, nw / size];
        }
    }
}

impl Fusion {
    /// How much a reading may correct the filter, from how far it sits from
    /// the field the filter knows: the first reading starts the estimate,
    /// and trusted ones keep it. A far reading weighs nothing; five in a
    /// row are the field having moved, not a burst, and the estimate jumps
    /// to meet them, whereupon the readings weigh something again.
    fn trust(&mut self, mag: [f32; 3]) -> f32 {
        let Some(known) = self.field else {
            self.field = Some(mag);
            return 1.0;
        };
        let size = |v: [f32; 3]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
        let known_size = size(known);
        if known_size == 0.0 {
            // Nothing to compare with; the estimate starts over.
            self.field = Some(mag);
            return 0.0;
        }
        let distance = (mag[0] - known[0])
            .hypot(mag[1] - known[1])
            .hypot(mag[2] - known[2]);
        let off = distance / known_size;
        if off >= 0.35 {
            self.field_rejects += 1;
            if self.field_rejects >= 5 {
                self.field = Some(mag);
                self.field_rejects = 0;
            }
            return 0.0;
        }
        self.field_rejects = 0;
        let weight = 1.0 - off / 0.35;
        self.field = Some([
            known[0] + 0.2 * weight * (mag[0] - known[0]),
            known[1] + 0.2 * weight * (mag[1] - known[1]),
            known[2] + 0.2 * weight * (mag[2] - known[2]),
        ]);
        weight
    }
}

fn unit(v: [f32; 3]) -> Option<[f32; 3]> {
    let size = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    (size > 1e-6).then(|| [v[0] / size, v[1] / size, v[2] / size])
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// Rotates `v` from the device's frame into the world's by `q`.
fn rot(q: &[f32; 4], v: [f32; 3]) -> [f32; 3] {
    let [x, y, z, w] = *q;
    [
        (1.0 - 2.0 * (y * y + z * z)) * v[0]
            + 2.0 * (x * y - z * w) * v[1]
            + 2.0 * (x * z + y * w) * v[2],
        2.0 * (x * y + z * w) * v[0]
            + (1.0 - 2.0 * (x * x + z * z)) * v[1]
            + 2.0 * (y * z - x * w) * v[2],
        2.0 * (x * z - y * w) * v[0]
            + 2.0 * (y * z + x * w) * v[1]
            + (1.0 - 2.0 * (x * x + y * y)) * v[2],
    ]
}

/// Rotates `v` from the world's frame into the device's by `q`.
fn inv_rot(q: &[f32; 4], v: [f32; 3]) -> [f32; 3] {
    let [x, y, z, w] = *q;
    rot(&[-x, -y, -z, w], v)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f32 = 100.0;

    /// Feeds a still phone at `RATE` Hz for `seconds`, flat, its top edge
    /// `turn` degrees clockwise from north, with `dip` degrees of field dip.
    fn feed_still(fusion: &mut Fusion, seconds: f32, turn: f32, dip: f32) {
        let r = -turn.to_radians();
        let (x, y, z, w) = {
            let (s, c) = (r / 2.0).sin_cos();
            (0.0, 0.0, s, c)
        };
        // The world's field points north and down; the device turned, so
        // the field reads rotated in the device's frame.
        let world = [
            0.0,
            40.0 * dip.to_radians().cos(),
            -40.0 * dip.to_radians().sin(),
        ];
        let mag = inv_rot(&[x, y, z, w], world);
        let accel = [0.0, 0.0, 9.81];
        for _ in 0..(seconds * RATE) as u32 {
            fusion.update([0.0, 0.0, 0.0], accel, mag, 1.0 / RATE);
        }
    }

    fn close(a: f64, b: f64, within: f64) -> bool {
        let d = (a - b).rem_euclid(360.0);
        d.min(360.0 - d) < within
    }

    #[test]
    fn a_flat_phone_facing_north_reads_north() {
        let mut f = Fusion::new();
        feed_still(&mut f, 3.0, 0.0, 0.0);
        let (x, y, z, w) = f.quaternion();
        let h = heading(x, y, z, w);
        assert!(close(h, 0.0, 2.0), "heading {h}");
    }

    #[test]
    fn turned_about_up_the_heading_follows() {
        for turn in [90.0f32, 180.0, 270.0] {
            let mut f = Fusion::new();
            feed_still(&mut f, 3.0, turn, 0.0);
            let (x, y, z, w) = f.quaternion();
            let h = heading(x, y, z, w);
            assert!(close(h, f64::from(turn), 2.0), "turn {turn}: heading {h}");
        }
    }

    #[test]
    fn the_field_dip_does_not_steal_the_heading() {
        // Adelaide's field dips about 60 degrees.
        let mut f = Fusion::new();
        feed_still(&mut f, 3.0, 0.0, 60.0);
        let (x, y, z, w) = f.quaternion();
        let h = heading(x, y, z, w);
        assert!(close(h, 0.0, 2.0), "heading {h}");
    }

    #[test]
    fn a_wrong_start_converges() {
        // Starts thinking the phone faces east; the field pulls it to the
        // phone's real 90 degrees.
        let mut f = Fusion::new();
        feed_still(&mut f, 8.0, 90.0, 0.0);
        let (x, y, z, w) = f.quaternion();
        let h = heading(x, y, z, w);
        assert!(close(h, 90.0, 2.0), "heading {h}");
    }

    #[test]
    fn a_radio_burst_does_not_turn_the_heading() {
        // A steady field, then one reading doubled in size, as a transmit
        // burst shoves the magnetometer: the heading holds.
        let mut f = Fusion::new();
        feed_still(&mut f, 3.0, 0.0, 0.0);
        for _ in 0..2 {
            f.update([0.0, 0.0, 0.0], [0.0, 0.0, 9.81], [40.0, 40.0, 0.0], 0.01);
        }
        feed_still(&mut f, 1.0, 0.0, 0.0);
        let (x, y, z, w) = f.quaternion();
        let h = heading(x, y, z, w);
        assert!(close(h, 0.0, 5.0), "heading {h}");
    }

    #[test]
    fn the_field_pointing_up_steers_no_less() {
        // Adelaide's field dips 60 degrees UP out of the ground; the
        // heading still follows the horizontal part.
        let mut f = Fusion::new();
        feed_still(&mut f, 3.0, 0.0, -60.0);
        let (x, y, z, w) = f.quaternion();
        let h = heading(x, y, z, w);
        assert!(close(h, 0.0, 2.0), "heading {h}");
    }

    #[test]
    fn the_field_moving_follows() {
        // Settled facing north, then the phone is turned to face east and
        // held there: the estimate of the field gives way, and the heading
        // comes to the turn.
        let mut f = Fusion::new();
        feed_still(&mut f, 3.0, 0.0, 0.0);
        feed_still(&mut f, 10.0, 90.0, 0.0);
        let (x, y, z, w) = f.quaternion();
        let h = heading(x, y, z, w);
        assert!(close(h, 90.0, 2.0), "heading {h}");
    }

    #[test]
    fn a_turn_of_the_gyro_carries_the_quaternion() {
        let mut f = Fusion::new();
        // A quarter turn about up, one degree a second, 90 seconds: the
        // world field holds still while the device turns under it. The
        // turn is clockwise from above, a negative rate about the screen's
        // normal.
        let world = [0.0, 40.0, 0.0];
        for step in 0..9000 {
            let (s, c) = (-step as f32 * 0.01_f32.to_radians() / 2.0).sin_cos();
            let mag = inv_rot(&[0.0, 0.0, s, c], world);
            f.update(
                [0.0, 0.0, -1.0f32.to_radians()],
                [0.0, 0.0, 9.81],
                mag,
                0.01,
            );
        }
        let (x, y, z, w) = f.quaternion();
        let h = heading(x, y, z, w);
        assert!(close(h, 90.0, 3.0), "heading {h}");
    }
}
