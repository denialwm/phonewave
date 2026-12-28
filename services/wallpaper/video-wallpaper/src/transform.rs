//! How a decoded picture is turned to stand upright, as a `wl_output`
//! transform: a clockwise turn by quarters, then a left to right mirror.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Transform {
    /// Clockwise quarter turns.
    pub turns: u8,
    pub mirrored: bool,
}

impl Transform {
    /// From the upper left of an MP4 matrix, `x' = a x + c y` and
    /// `y' = b x + d y`. Upright when it is no turn by quarters.
    pub fn of_matrix([a, b, c, d]: [i64; 4]) -> Self {
        let sign = |value: i64| value.signum();
        // Slight shears and scales come from no camera; the larger entry of
        // each row says where the axis goes.
        let (a, c) = if a.abs() >= c.abs() {
            (sign(a), 0)
        } else {
            (0, sign(c))
        };
        let (b, d) = if d.abs() >= b.abs() {
            (0, sign(d))
        } else {
            (sign(b), 0)
        };
        let determinant = a * d - b * c;
        if determinant == 0 {
            return Self::default();
        }
        let mirrored = determinant < 0;
        // Without the mirror what is left is a rotation: its first column is
        // the cosine and sine.
        let cosine = if mirrored { -a } else { a };
        let turns = match (cosine, b) {
            (1, _) => 0,
            (_, 1) => 1,
            (-1, _) => 2,
            _ => 3,
        };
        Self { turns, mirrored }
    }

    /// The size of a `width` by `height` picture once upright.
    pub fn size(self, (width, height): (u32, u32)) -> (u32, u32) {
        if self.turns % 2 == 1 {
            (height, width)
        } else {
            (width, height)
        }
    }

    /// The pixel of a `width` by `height` picture that shows at `x`, `y`
    /// once upright.
    pub fn source(self, x: u32, y: u32, (width, height): (u32, u32)) -> (u32, u32) {
        let x = if self.mirrored {
            self.size((width, height)).0 - 1 - x
        } else {
            x
        };
        match self.turns {
            0 => (x, y),
            1 => (y, height - 1 - x),
            2 => (width - 1 - x, height - 1 - y),
            _ => (width - 1 - y, x),
        }
    }

    /// Where a rectangle (x, y, width, height) of a buffer lies once the
    /// buffer is upright.
    pub fn rectangle(self, [x, y, w, h]: [u32; 4], (width, height): (u32, u32)) -> [u32; 4] {
        let [left, top, w, h] = match self.turns {
            0 => [x, y, w, h],
            1 => [height - y - h, x, h, w],
            2 => [width - x - w, height - y - h, w, h],
            _ => [y, width - x - w, h, w],
        };
        let left = if self.mirrored {
            self.size((width, height)).0 - left - w
        } else {
            left
        };
        [left, top, w, h]
    }
}

#[cfg(test)]
mod tests {
    use super::Transform;

    fn turned(turns: u8, mirrored: bool) -> Transform {
        Transform { turns, mirrored }
    }

    #[test]
    fn reads_a_camera_s_matrix() {
        assert_eq!(Transform::of_matrix([1, 0, 0, 1]), turned(0, false));
        // Filmed upright: a quarter turn clockwise.
        assert_eq!(Transform::of_matrix([0, 1, -1, 0]), turned(1, false));
        assert_eq!(Transform::of_matrix([-1, 0, 0, -1]), turned(2, false));
        assert_eq!(Transform::of_matrix([0, -1, 1, 0]), turned(3, false));
        assert_eq!(Transform::of_matrix([-1, 0, 0, 1]), turned(0, true));
        assert_eq!(Transform::of_matrix([1, 0, 0, -1]), turned(2, true));
        assert_eq!(Transform::of_matrix([0, 0, 0, 0]), turned(0, false));
    }

    #[test]
    fn a_rectangle_covers_the_pixels_it_names() {
        // Each pixel of a rectangle in the buffer lands in the turned
        // rectangle, and the matrix agrees with the pixels.
        let size = (7, 5);
        let rect = [1, 2, 4, 2];
        for matrix in [
            [1, 0, 0, 1],
            [0, 1, -1, 0],
            [-1, 0, 0, -1],
            [0, -1, 1, 0],
            [-1, 0, 0, 1],
            [1, 0, 0, -1],
            [0, 1, 1, 0],
            [0, -1, -1, 0],
        ] {
            let transform = Transform::of_matrix(matrix);
            let (width, height) = transform.size(size);
            let [x, y, w, h] = transform.rectangle(rect, size);
            for ty in 0..height {
                for tx in 0..width {
                    let (sx, sy) = transform.source(tx, ty, size);
                    let within = |px, py, [x, y, w, h]: [u32; 4]| {
                        px >= x && px < x + w && py >= y && py < y + h
                    };
                    assert_eq!(within(tx, ty, [x, y, w, h]), within(sx, sy, rect));
                    // Around the centers, doubled to stay whole.
                    let (cx, cy) = (2 * sx as i64 - 6, 2 * sy as i64 - 4);
                    let [a, b, c, d] = matrix;
                    assert_eq!(a * cx + c * cy, 2 * tx as i64 - (width as i64 - 1));
                    assert_eq!(b * cx + d * cy, 2 * ty as i64 - (height as i64 - 1));
                }
            }
        }
    }
}
