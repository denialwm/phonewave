//! Loudness as ITU-R BS.1770 measures it, so tones of different instruments
//! can be made equally loud.

/// One second-order filter, coefficients for 48 kHz.
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}

impl Biquad {
    fn run(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

/// The K weighting: a shelf for the head and a high pass.
fn weighted_squares(channel: &[f32]) -> Vec<f64> {
    let mut shelf = Biquad {
        b: [1.53512485958697, -2.69169618940638, 1.19839281085285],
        a: [-1.69065929318241, 0.73248077421585],
        z: [0.0; 2],
    };
    let mut high = Biquad {
        b: [1.0, -2.0, 1.0],
        a: [-1.99004745483398, 0.99007225036621],
        z: [0.0; 2],
    };
    channel
        .iter()
        .map(|&x| high.run(shelf.run(f64::from(x))).powi(2))
        .collect()
}

/// The loudest `window` seconds, in LUFS. With a window as long as the tone,
/// the loudness of all of it.
pub fn loudest(left: &[f32], right: &[f32], window: f32) -> f64 {
    let squares: Vec<f64> = weighted_squares(left)
        .into_iter()
        .zip(weighted_squares(right))
        .map(|(l, r)| l + r)
        .collect();
    let window = ((window * crate::wav::SAMPLE_RATE as f32) as usize).min(squares.len());
    if window == 0 {
        return f64::NEG_INFINITY;
    }
    let mut sum: f64 = squares[..window].iter().sum();
    let mut most = sum;
    for i in window..squares.len() {
        sum += squares[i] - squares[i - window];
        most = most.max(sum);
    }
    -0.691 + 10.0 * (most / window as f64).max(1e-12).log10()
}
