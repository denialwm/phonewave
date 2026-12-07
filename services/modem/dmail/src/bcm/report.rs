//! The receiver's position report: MeIf 0x8101, one a second while the
//! session runs. Its data is a u16 length and a bit-packed record read MSB
//! first from little-endian 32-bit words. Only reports of kind 3 carry a
//! position and satellites; the receiver sends others between them.

/// The report kind that carries a position.
const POSITION: u32 = 3;

/// One report of kind 3.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Epoch {
    /// Degrees, while the receiver has a position.
    pub position: Option<(f64, f64)>,
    /// Metres above the WGS 84 ellipsoid.
    pub altitude: Option<f64>,
    /// The geoid's height above the ellipsoid, metres.
    pub geoid: f64,
    /// The receiver's estimate of its horizontal error, metres.
    pub error: u32,
    pub hdop: f64,
    /// Metres a second.
    pub speed: Option<f64>,
    /// Degrees from true north.
    pub track: Option<f64>,
    /// Unix milliseconds.
    pub time_ms: Option<u64>,
    /// How many satellites the fix used, when the record says.
    pub used: Option<u32>,
    pub signals: Vec<Signal>,
}

/// One satellite signal the receiver lists.
#[derive(Clone, Debug, PartialEq)]
pub struct Signal {
    pub system: System,
    /// PRN, or GLONASS slot; for SBAS the PRN less 119.
    pub id: u8,
    pub used: bool,
    /// 0 the first band (L1, E1, B1I, G1), 2 the second (L5, E5a, B2a);
    /// the receiver never sent the others here.
    pub band: u8,
    /// dB-Hz.
    pub cn0: u8,
    /// Degrees, when the receiver knows where the satellite is.
    pub sky: Option<(f64, f64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum System {
    Gps,
    Sbas,
    Glonass,
    Qzss,
    Beidou,
    Galileo,
    Navic,
}

impl System {
    fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            0 => Self::Gps,
            1 => Self::Sbas,
            2 => Self::Glonass,
            3 => Self::Qzss,
            5 => Self::Beidou,
            6 => Self::Galileo,
            7 => Self::Navic,
            _ => return None,
        })
    }
}

/// MSB-first bits over little-endian u32 words; past the end it reads
/// zeros and remembers that it overran.
struct Bits<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn bits(&self) -> usize {
        self.bytes.len().div_ceil(4) * 32
    }

    fn u(&mut self, width: u32) -> u32 {
        let mut v = 0u32;
        for _ in 0..width {
            let (word, bit) = (self.pos / 32, 31 - self.pos % 32);
            let byte = word * 4 + bit / 8;
            let b = self.bytes.get(byte).map_or(0, |b| (b >> (bit % 8)) & 1);
            v = v << 1 | u32::from(b);
            self.pos += 1;
        }
        v
    }

    fn s(&mut self, width: u32) -> i32 {
        let v = self.u(width);
        if width < 32 && v >> (width - 1) != 0 {
            (i64::from(v) - (1i64 << width)) as i32
        } else {
            v as i32
        }
    }

    fn skip(&mut self, width: usize) {
        self.pos += width;
    }

    fn flag(&mut self) -> bool {
        self.u(1) != 0
    }
}

/// Reads a position report's data. None when it is not one this knows, or
/// runs past its end; `Some(None)` for a report of another kind.
pub fn parse(data: &[u8]) -> Option<Option<Epoch>> {
    let len = usize::from(u16::from_le_bytes([*data.first()?, *data.get(1)?]));
    let bytes = data.get(2..2 + len)?;
    let mut b = Bits { bytes, pos: 0 };
    b.skip(4 + 16); // why it was sent, how many remain
    if b.u(3) != POSITION {
        return Some(None);
    }
    b.skip(16 + 3 * 32); // request ids
    if b.u(2) != 0 {
        return None;
    }
    let version = if b.flag() { b.u(8) } else { 0 };
    if version < 1 {
        return None;
    }
    let mut has = [false; 11];
    for h in &mut has {
        *h = b.flag();
    }
    let [
        has_altitude,
        _,
        has_position,
        has_track,
        has_time,
        has_speed,
        _,
        has_signals,
        ..,
    ] = has;
    // The newer layout follows each value with 16 bits this does not read.
    let extra = if version > 2 { 16 } else { 0 };

    let mut e = Epoch {
        error: b.u(10),
        ..Epoch::default()
    };
    b.skip(32);
    e.geoid = f64::from(b.s(16)) / 64.0;
    e.hdop = f64::from(b.s(16)) / 64.0;
    b.skip(16);
    if has_position {
        let degrees = |v: i32| f64::from(v) / f64::from(1 << 23);
        e.position = Some((degrees(b.s(32)), degrees(b.s(32))));
        if has_altitude {
            e.altitude = Some(b.s(16).into());
            b.skip(extra);
        }
    }
    if has_speed {
        e.speed = Some(f64::from(b.s(16)) / 64.0);
        b.skip(extra);
    }
    if has_track {
        e.track = Some(f64::from(b.s(16)) / 64.0);
        b.skip(extra);
    }
    b.skip(3 * 16 + 32);
    if has_time {
        let days = u64::from(b.u(16));
        let ms = u64::from(b.u(32));
        e.time_ms = Some(days * 86_400_000 + ms);
    }
    if has_signals {
        let n = b.u(8);
        if version >= 2 {
            e.used = Some(b.u(8));
        }
        for _ in 0..n {
            let id = b.u(8) as u8;
            let flags = b.u(8) as u8;
            let elevation = f64::from(b.s(16) / 64);
            let azimuth = f64::from(b.s(16) / 64);
            let cn0 = b.u(8) as u8;
            let Some(system) = System::from_code(flags & 0xf) else {
                continue;
            };
            if id & 0x3f == 0 {
                continue;
            }
            e.signals.push(Signal {
                system,
                id: id & 0x3f,
                used: id & 0xc0 != 0,
                band: cn0 >> 6,
                cn0: cn0 & 0x3f,
                sky: (flags & 0x10 != 0).then_some((elevation, azimuth.rem_euclid(360.0))),
            });
        }
    }
    (b.pos <= b.bits()).then_some(Some(e))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes bits MSB first into little-endian u32 words, as the receiver.
    #[derive(Default)]
    struct Writer {
        bits: Vec<bool>,
    }

    impl Writer {
        fn put(&mut self, width: u32, v: i64) -> &mut Self {
            for i in (0..width).rev() {
                self.bits.push((v >> i) & 1 != 0);
            }
            self
        }

        fn data(&self) -> Vec<u8> {
            let mut words = vec![0u32; self.bits.len().div_ceil(32)];
            for (i, &bit) in self.bits.iter().enumerate() {
                if bit {
                    words[i / 32] |= 1 << (31 - i % 32);
                }
            }
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            let mut data = (bytes.len() as u16).to_le_bytes().to_vec();
            data.extend(bytes);
            data
        }
    }

    fn header(w: &mut Writer, kind: i64) {
        w.put(4, 1).put(16, 0).put(3, kind);
    }

    #[test]
    fn reads_a_fix() {
        let mut w = Writer::default();
        header(&mut w, 3);
        w.put(16, 0).put(32, 1).put(32, 2).put(32, 3);
        w.put(2, 0).put(1, 1).put(8, 3); // version 3
        // altitude, -, position, track, time, speed, -, signals, -, -, -
        for h in [1, 0, 1, 1, 1, 1, 0, 1, 0, 0, 0] {
            w.put(1, h);
        }
        w.put(10, 7).put(32, 0);
        w.put(16, -30 * 64).put(16, 80).put(16, 0); // geoid -30 m, hdop 1.25
        // A made-up place: 12.5 N, 45.25 W.
        w.put(32, (12.5 * 8_388_608.0) as i64)
            .put(32, (-45.25 * 8_388_608.0) as i64);
        w.put(16, 120).put(16, 0); // altitude
        w.put(16, 2 * 64).put(16, 0); // speed 2 m/s
        w.put(16, 90 * 64 + 32).put(16, 0); // track 90.5
        w.put(16, 0).put(16, 0).put(16, 0).put(32, 0);
        w.put(16, 20_000).put(32, 3_600_000); // 2024-10-04 01:00 UTC
        w.put(8, 4).put(8, 1);
        // GPS 5 used, heard on L1 at 40 dB-Hz, at 30 / 270 degrees.
        w.put(8, 0x45)
            .put(8, 0x10)
            .put(16, 30 * 64)
            .put(16, -90 * 64)
            .put(8, 40);
        // Galileo 11 on E5a, sky unknown.
        w.put(8, 11)
            .put(8, 0x06)
            .put(16, 0)
            .put(16, 0)
            .put(8, 0x80 | 33);
        // A constellation this does not know, and an empty slot: skipped.
        w.put(8, 3).put(8, 0x04).put(16, 0).put(16, 0).put(8, 20);
        w.put(8, 0).put(8, 0x00).put(16, 0).put(16, 0).put(8, 0);

        let e = parse(&w.data()).unwrap().unwrap();
        assert_eq!(e.position, Some((12.5, -45.25)));
        assert_eq!(e.altitude, Some(120.0));
        assert_eq!(e.geoid, -30.0);
        assert_eq!(e.error, 7);
        assert_eq!(e.hdop, 1.25);
        assert_eq!(e.speed, Some(2.0));
        assert_eq!(e.track, Some(90.5));
        assert_eq!(e.time_ms, Some(20_000 * 86_400_000 + 3_600_000));
        assert_eq!(e.used, Some(1));
        assert_eq!(
            e.signals,
            vec![
                Signal {
                    system: System::Gps,
                    id: 5,
                    used: true,
                    band: 0,
                    cn0: 40,
                    sky: Some((30.0, 270.0)),
                },
                Signal {
                    system: System::Galileo,
                    id: 11,
                    used: false,
                    band: 2,
                    cn0: 33,
                    sky: None,
                },
            ]
        );
    }

    #[test]
    fn other_kinds_carry_nothing() {
        let mut w = Writer::default();
        header(&mut w, 4);
        assert_eq!(parse(&w.data()), Some(None));
    }

    #[test]
    fn searching_has_no_position() {
        let mut w = Writer::default();
        header(&mut w, 3);
        w.put(16, 0)
            .put(32, 0)
            .put(32, 0)
            .put(32, 0)
            .put(2, 0)
            .put(1, 1)
            .put(8, 2);
        for h in [0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0] {
            w.put(1, h);
        }
        w.put(10, 0)
            .put(32, 0)
            .put(16, 0)
            .put(16, 99 * 64)
            .put(16, 0);
        w.put(48, 0).put(32, 0);
        w.put(8, 1).put(8, 0);
        w.put(8, 9).put(8, 0x02).put(16, 0).put(16, 0).put(8, 25);
        let e = parse(&w.data()).unwrap().unwrap();
        assert_eq!(e.position, None);
        assert_eq!(e.time_ms, None);
        assert_eq!(e.signals.len(), 1);
        assert_eq!(e.signals[0].system, System::Glonass);
    }

    #[test]
    fn refuses_a_short_or_unversioned_record() {
        assert_eq!(parse(&[10, 0, 1, 2]), None);
        let mut w = Writer::default();
        header(&mut w, 3);
        w.put(16, 0)
            .put(32, 0)
            .put(32, 0)
            .put(32, 0)
            .put(2, 0)
            .put(1, 0);
        assert_eq!(parse(&w.data()), None);
    }
}
