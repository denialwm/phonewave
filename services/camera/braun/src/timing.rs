//! A sensor mode's timing, as its driver states it: a line is the mode's
//! width and the horizontal blanking at the pixel rate, a frame is the
//! mode's lines and the vertical blanking. Every mode has its own, so it is
//! read again whenever the sensor changes mode.

/// The line time in microseconds of a mode `width` pixels wide with
/// `hblank` pixels of horizontal blanking, at `pixel_rate` pixels a second.
pub fn line_us(width: u32, hblank: i64, pixel_rate: i64) -> Option<f32> {
    (pixel_rate > 0 && hblank >= 0)
        .then(|| (width as f64 + hblank as f64) / pixel_rate as f64 * 1e6)
        .map(|us| us as f32)
}

/// The vertical blanking control's range.
#[derive(Clone, Copy, Debug)]
pub struct Blanking {
    pub min: i64,
    pub max: i64,
    pub step: i64,
    pub default: i64,
}

/// The vertical blanking that runs a mode `height` lines high, of lines of
/// `line_us`, at `fps` frames a second, or at the mode's own rate (the
/// driver's default) when none is asked; within what the sensor takes.
pub fn vblank(fps: Option<u32>, line_us: f32, height: u32, range: Blanking) -> i64 {
    let wanted = match fps {
        Some(fps) if fps > 0 && line_us > 0.0 => {
            (1e6 / fps as f64 / line_us as f64).round() as i64 - height as i64
        }
        _ => range.default,
    };
    let step = range.step.max(1);
    (wanted.clamp(range.min, range.max.max(range.min)) - range.min) / step * step + range.min
}

/// The frame rate of a mode `height` lines high with `vblank` lines of
/// vertical blanking, of lines of `line_us`.
pub fn fps(line_us: f32, height: u32, vblank: i64) -> f32 {
    1e6 / ((height as i64 + vblank) as f32 * line_us)
}

#[cfg(test)]
mod tests {
    use super::{Blanking, fps, line_us, vblank};

    const OPEN: Blanking = Blanking {
        min: 16,
        max: 60000,
        step: 1,
        default: 100,
    };

    #[test]
    fn line_time_needs_a_pixel_rate() {
        assert_eq!(line_us(4096, 100, 0), None);
        assert_eq!(line_us(4096, -1, 1), None);
        let us = line_us(4096, 2371, 760_800_000).unwrap();
        assert!((us - 8.5003).abs() < 1e-3, "{us}");
    }

    /// A 4:3 mode and a 16:9 one of another line length: blanking from the
    /// 4:3 line time runs the 16:9 mode fast (an ultrawide at 39 fps).
    #[test]
    fn each_mode_runs_at_its_own_line_time() {
        let rate = 760_800_000;
        let wide = line_us(4096, 4945 - 4096, rate).unwrap();
        let tall = line_us(4096, 6467 - 4096, rate).unwrap();
        let right = vblank(Some(30), wide, 2304, OPEN);
        assert!((fps(wide, 2304, right) - 30.0).abs() < 0.05);
        let stale = vblank(Some(30), tall, 2304, OPEN);
        assert!(fps(wide, 2304, stale) > 38.0);
    }

    #[test]
    fn blanking_stays_in_range() {
        let range = Blanking {
            min: 20,
            max: 1000,
            step: 4,
            default: 64,
        };
        assert_eq!(vblank(None, 10.0, 1000, range), 64);
        assert_eq!(vblank(Some(1000), 10.0, 1000, range), 20);
        assert_eq!(vblank(Some(1), 10.0, 1000, range), 1000);
        assert_eq!((vblank(Some(90), 10.0, 1000, range) - 20) % 4, 0);
    }
}
