//! How the sensor core's axes sit against the screen.
//!
//! Everything steinerd offers is in the screen's frame: x to the right edge,
//! y to the top edge, z out of the glass. The sensor core's frame is the
//! vendor's choice; where its y is not the screen's top edge, the boot
//! image's tail says which of its axes is, in `steinerd/top`: `+y` (the
//! default), `+x`, `-y` or `-x`. Both frames share z.
//!
//! Where the core hands on a magnetometer's axes in another frame than the
//! accelerometer's, `steinerd/mag-top` names the magnetometer's axis that
//! points to the top edge, the same way; without it the magnetometer is
//! taken to share the accelerometer's frame.

use std::fs;
use std::path::Path;

/// The file a boot image carries in its tail, which the phone mounts as its
/// modules folder.
const TAIL_FILE: &str = "steinerd/top";

/// The tail's file for the magnetometer's top axis.
const MAG_TAIL_FILE: &str = "steinerd/mag-top";

/// Optional full magnetometer axis map, in the same `x=+y y=+x z=+z` form as
/// the sensor core's registry `.orient` files. Like `mag-top`, it overrides
/// the accelerometer's frame for the magnetometer.
const MAG_MAP_FILE: &str = "steinerd/mag";

/// The sensor core's axis that points to the screen's top edge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Frame {
    #[default]
    Y,
    X,
    NegY,
    NegX,
}

impl Frame {
    /// The frame the booted kernel's tail names; the screen's own without
    /// one.
    pub fn load() -> Self {
        Self::read(TAIL_FILE).unwrap_or_default()
    }

    /// The magnetometer's frame the booted kernel's tail names; `core`, the
    /// accelerometer's, without one.
    pub fn load_mag(core: Self) -> Self {
        Self::read(MAG_TAIL_FILE).unwrap_or(core)
    }

    /// The frame in the tail's `file`, if it has one that reads.
    fn read(file: &str) -> Option<Self> {
        let release = fs::read_to_string("/proc/sys/kernel/osrelease").ok()?;
        let path = Path::new("/usr/lib/modules")
            .join(release.trim())
            .join(file);
        let text = fs::read_to_string(&path).ok()?;
        let frame = Self::parse(text.trim());
        if frame.is_none() {
            eprintln!(
                "steinerd: {}: {:?} is not +y, +x, -y or -x",
                path.display(),
                text.trim()
            );
        }
        frame
    }

    fn parse(axis: &str) -> Option<Self> {
        Some(match axis {
            "+y" => Self::Y,
            "+x" => Self::X,
            "-y" => Self::NegY,
            "-x" => Self::NegX,
            _ => return None,
        })
    }

    /// A vector of the sensor core in the screen's frame.
    pub fn vector(self, x: f32, y: f32, z: f32) -> (f32, f32, f32) {
        match self {
            Self::Y => (x, y, z),
            Self::X => (-y, x, z),
            Self::NegY => (-x, -y, z),
            Self::NegX => (y, -x, z),
        }
    }

    /// The sensor core's attitude (x, y, z, w) as the screen's: the same
    /// turn, after the quarter turns about z from the screen's frame to the
    /// core's.
    pub fn attitude(self, x: f32, y: f32, z: f32, w: f32) -> (f32, f32, f32, f32) {
        let (s, c) = match self {
            Self::Y => return (x, y, z, w),
            Self::X => (
                -std::f32::consts::FRAC_1_SQRT_2,
                std::f32::consts::FRAC_1_SQRT_2,
            ),
            Self::NegY => (1.0, 0.0),
            Self::NegX => (
                std::f32::consts::FRAC_1_SQRT_2,
                std::f32::consts::FRAC_1_SQRT_2,
            ),
        };
        (x * c + y * s, y * c - x * s, w * s + z * c, w * c - z * s)
    }
}

/// A magnetometer's axes against the screen's, from the tail's
/// `steinerd/mag` file, e.g. `x=+y y=+x z=+z` (screen x is raw +y, ...).
/// A mount can be a reflection: the sensor core's registry uses that for the
/// Pixel 5's LIS2MDL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MagFrame {
    /// For each screen axis, the raw axis (0 x, 1 y, 2 z) and its sign.
    map: [(u8, bool); 3],
}

impl Default for MagFrame {
    fn default() -> Self {
        Self::from_frame(Frame::default())
    }
}

impl MagFrame {
    /// The magnetometer's map from `steinerd/mag`, else the top-axis frame
    /// from `steinerd/mag-top`, else `core`.
    pub fn load(core: Frame) -> Self {
        if let Some(frame) = Self::read_map() {
            return frame;
        }
        Self::from_frame(Frame::load_mag(core))
    }

    fn read_map() -> Option<Self> {
        let release = fs::read_to_string("/proc/sys/kernel/osrelease").ok()?;
        let path = Path::new("/usr/lib/modules")
            .join(release.trim())
            .join(MAG_MAP_FILE);
        let text = fs::read_to_string(&path).ok()?;
        let frame = Self::parse(&text);
        if frame.is_none() {
            eprintln!(
                "steinerd: {}: invalid magnetometer axis map",
                path.display()
            );
        }
        frame
    }

    pub fn from_frame(frame: Frame) -> Self {
        match frame {
            Frame::Y => Self {
                map: [(0, false), (1, false), (2, false)],
            },
            Frame::X => Self {
                map: [(1, true), (0, false), (2, false)],
            },
            Frame::NegY => Self {
                map: [(0, true), (1, true), (2, false)],
            },
            Frame::NegX => Self {
                map: [(1, false), (0, true), (2, false)],
            },
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        let mut map = [None; 3];
        for token in text.split_whitespace() {
            let (target, source) = token.split_once('=')?;
            let target = axis_index(target.trim())?;
            let source = source.trim();
            let bytes = source.as_bytes();
            if bytes.len() != 2 || (bytes[0] != b'+' && bytes[0] != b'-') {
                return None;
            }
            let raw = axis_index(std::str::from_utf8(&bytes[1..]).ok()?)? as u8;
            if map[target].is_some() {
                return None;
            }
            map[target] = Some((raw, bytes[0] == b'-'));
        }
        let [x, y, z] = map;
        Some(Self { map: [x?, y?, z?] })
    }

    pub fn vector(self, x: f32, y: f32, z: f32) -> (f32, f32, f32) {
        let raw = [x, y, z];
        let out = self.map.map(|(axis, neg)| {
            let value = raw[axis as usize];
            if neg {
                -value
            } else {
                value
            }
        });
        (out[0], out[1], out[2])
    }
}

fn axis_index(s: &str) -> Option<usize> {
    match s {
        "x" => Some(0),
        "y" => Some(1),
        "z" => Some(2),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{Frame, MagFrame};

    #[test]
    fn the_named_axis_becomes_the_top_edge() {
        assert_eq!(Frame::Y.vector(0.0, 9.8, 0.0), (0.0, 9.8, 0.0));
        assert_eq!(Frame::X.vector(9.8, 0.0, 0.0), (-0.0, 9.8, 0.0));
        assert_eq!(Frame::NegY.vector(0.0, -9.8, 0.0), (-0.0, 9.8, 0.0));
        assert_eq!(Frame::NegX.vector(-9.8, 0.0, 0.0), (0.0, 9.8, 0.0));
    }

    #[test]
    fn frames_stay_right_handed() {
        // The screen's right edge, where the core's y points away from it.
        assert_eq!(Frame::X.vector(0.0, -1.0, 0.0), (1.0, 0.0, 0.0));
        assert_eq!(Frame::NegX.vector(0.0, 1.0, 0.0), (1.0, -0.0, 0.0));
    }

    #[test]
    fn attitude_turns_with_the_frame() {
        // Lying flat with the core's x to the north: the screen's top edge
        // points north, so in its own frame the screen is not turned.
        let half = std::f32::consts::FRAC_1_SQRT_2;
        // The core's frame turned 90 degrees counterclockwise about up puts
        // its x on north.
        let (x, y, z, w) = Frame::X.attitude(0.0, 0.0, half, half);
        assert!(
            x.abs() < 1e-6 && y.abs() < 1e-6 && z.abs() < 1e-6,
            "{x} {y} {z}"
        );
        assert!((w - 1.0).abs() < 1e-6, "{w}");
    }

    #[test]
    fn only_the_four_axes_parse() {
        assert_eq!(Frame::parse("+x"), Some(Frame::X));
        assert_eq!(Frame::parse("x"), None);
    }

    #[test]
    fn parses_and_applies_mag_map() {
        let f = MagFrame::parse("x=+y y=+x z=+z").unwrap();
        assert_eq!(f.vector(1.0, 2.0, 3.0), (2.0, 1.0, 3.0));
        let g = MagFrame::parse("x=-y y=+x z=-z").unwrap();
        assert_eq!(g.vector(1.0, 2.0, 3.0), (-2.0, 1.0, -3.0));
        assert!(MagFrame::parse("x=+y").is_none());
        assert!(MagFrame::parse("x=+y y=+x z=+z x=+x").is_none());
        assert!(MagFrame::parse("x=+q y=+x z=+z").is_none());
    }

    #[test]
    fn top_axis_frames_match_the_axis_map() {
        for frame in [Frame::Y, Frame::X, Frame::NegY, Frame::NegX] {
            let mapped = MagFrame::from_frame(frame);
            assert_eq!(mapped.vector(1.0, 2.0, 3.0), frame.vector(1.0, 2.0, 3.0));
        }
    }
}
