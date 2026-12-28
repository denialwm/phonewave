//! Fragmented MP4 (ISO BMFF) for one video track: `ftyp` and `moov` once
//! the encoder has given its parameter sets, then a `moof` + `mdat` per
//! fragment, one key frame and what follows it. Nothing is written back,
//! so the file is playable up to the last whole fragment if braun stops
//! early, and the output need not be seekable.
//!
//! The track is stored as the sensor reads out; how to turn it upright is
//! the matrix in `tkhd`, as phones do. No B-frames: decode order is
//! presentation order.

use std::io::{self, Write};

use crate::encode::{Codec, Packet};

/// Media time units per second: the usual for video.
pub const TIMESCALE: u32 = 90_000;
/// A fragment ends at the first key frame after this long, or at this
/// many times as long without one. The encoder places a key frame every
/// second's worth of frames, which a frame's rounding can put just short of
/// a second: a key frame within this margin of it ends the fragment too.
const FRAGMENT_US: i64 = 1_000_000;
const FRAGMENT_MARGIN_US: i64 = 10_000;
const TRACK: u32 = 1;

/// Sample flags: a sync sample, and one that depends on others.
const SYNC: u32 = 0x0200_0000;
const NON_SYNC: u32 = 0x0101_0000;

/// A box under construction: its size is filled in by `end`.
struct Atom {
    data: Vec<u8>,
    open: Vec<usize>,
}

impl Atom {
    fn new() -> Self {
        Self {
            data: Vec::new(),
            open: Vec::new(),
        }
    }

    fn begin(&mut self, kind: &[u8; 4]) -> &mut Self {
        self.open.push(self.data.len());
        self.data.extend_from_slice(&[0; 4]);
        self.data.extend_from_slice(kind);
        self
    }

    /// A full box: with its version and flags.
    fn full(&mut self, kind: &[u8; 4], version: u8, flags: u32) -> &mut Self {
        self.begin(kind);
        self.u32(u32::from(version) << 24 | flags)
    }

    fn end(&mut self) -> &mut Self {
        let start = self.open.pop().expect("an open box");
        let size = (self.data.len() - start) as u32;
        self.data[start..start + 4].copy_from_slice(&size.to_be_bytes());
        self
    }

    fn u8(&mut self, value: u8) -> &mut Self {
        self.data.push(value);
        self
    }
    fn u16(&mut self, value: u16) -> &mut Self {
        self.data.extend_from_slice(&value.to_be_bytes());
        self
    }
    fn u32(&mut self, value: u32) -> &mut Self {
        self.data.extend_from_slice(&value.to_be_bytes());
        self
    }
    fn u64(&mut self, value: u64) -> &mut Self {
        self.data.extend_from_slice(&value.to_be_bytes());
        self
    }
    fn bytes(&mut self, bytes: &[u8]) -> &mut Self {
        self.data.extend_from_slice(bytes);
        self
    }
    fn zeros(&mut self, count: usize) -> &mut Self {
        self.data.resize(self.data.len() + count, 0);
        self
    }
}

/// The transformation matrix that shows the stored picture turned
/// `rotation` degrees clockwise, as `tkhd` and `mvhd` hold it (16.16 and
/// 2.30 fixed point).
pub fn matrix(rotation: u32, width: u32, height: u32) -> [i32; 9] {
    const ONE: i32 = 0x1_0000;
    const W: i32 = 0x4000_0000;
    let (w, h) = ((width as i32) << 16, (height as i32) << 16);
    match rotation % 360 {
        90 => [0, ONE, 0, -ONE, 0, 0, h, 0, W],
        180 => [-ONE, 0, 0, 0, -ONE, 0, w, h, W],
        270 => [0, -ONE, 0, ONE, 0, 0, 0, w, W],
        _ => [ONE, 0, 0, 0, ONE, 0, 0, 0, W],
    }
}

/// An SPS or VPS without its emulation prevention bytes.
fn unescape(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &byte in nal {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        out.push(byte);
    }
    out
}

/// `avcC` from an SPS and a PPS: 4-byte lengths, 8-bit 4:2:0.
fn avcc(atom: &mut Atom, sps: &[u8], pps: &[u8]) {
    let profile = sps.get(1).copied().unwrap_or(100);
    atom.begin(b"avcC")
        .u8(1)
        .u8(profile)
        .u8(sps.get(2).copied().unwrap_or(0))
        .u8(sps.get(3).copied().unwrap_or(40))
        .u8(0xff)
        .u8(0xe1)
        .u16(sps.len() as u16)
        .bytes(sps)
        .u8(1)
        .u16(pps.len() as u16)
        .bytes(pps);
    if matches!(profile, 100 | 110 | 122 | 144) {
        // chroma_format_idc 1, 8-bit luma and chroma, no SPS extensions.
        atom.u8(0xfc | 1).u8(0xf8).u8(0xf8).u8(0);
    }
    atom.end();
}

/// `hvcC` from a VPS, an SPS and a PPS: the general profile, tier and
/// level come from the SPS.
fn hvcc(atom: &mut Atom, vps: &[u8], sps: &[u8], pps: &[u8]) {
    let rbsp = unescape(sps);
    // NAL header (2), VPS id / sub-layers / nesting (1), then the 12 bytes
    // of the general profile_tier_level.
    let mut ptl = [0u8; 12];
    if let Some(general) = rbsp.get(3..15) {
        ptl.copy_from_slice(general);
    } else {
        // Main, level 4.1.
        ptl = [1, 0x60, 0, 0, 0, 0x90, 0, 0, 0, 0, 0, 123];
    }
    atom.begin(b"hvcC")
        .u8(1)
        .bytes(&ptl)
        .u16(0xf000)
        .u8(0xfc)
        .u8(0xfc | 1)
        .u8(0xf8)
        .u8(0xf8)
        .u16(0)
        // constantFrameRate 0, one temporal layer, nested, 4-byte lengths.
        .u8(0x0f)
        .u8(3);
    for (kind, nal) in [(32u8, vps), (33, sps), (34, pps)] {
        atom.u8(0x80 | kind).u16(1).u16(nal.len() as u16).bytes(nal);
    }
    atom.end();
}

/// What the track is.
#[derive(Clone, Copy, Debug)]
pub struct Track {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    /// Clockwise turn that shows it upright.
    pub rotation: u32,
}

/// `ftyp` and `moov`.
fn header(track: &Track, headers: &[Vec<u8>]) -> io::Result<Vec<u8>> {
    let wanted = if track.codec == Codec::Hevc { 3 } else { 2 };
    if headers.len() < wanted {
        return Err(io::Error::other("no parameter sets from the encoder"));
    }
    let mut atom = Atom::new();
    let brand = match track.codec {
        Codec::H264 => b"avc1",
        Codec::Hevc => b"hvc1",
    };
    atom.begin(b"ftyp")
        .bytes(b"iso6")
        .u32(0)
        .bytes(b"iso6")
        .bytes(b"isom")
        .bytes(b"iso2")
        .bytes(b"mp41")
        .bytes(brand)
        .end();

    atom.begin(b"moov");
    atom.full(b"mvhd", 0, 0)
        .u32(0)
        .u32(0)
        .u32(1000)
        .u32(0)
        .u32(0x0001_0000)
        .u16(0x0100)
        .zeros(10);
    for value in matrix(0, 0, 0) {
        atom.u32(value as u32);
    }
    atom.zeros(24).u32(TRACK + 1).end();

    atom.begin(b"trak");
    // Enabled, in the movie, in the preview.
    atom.full(b"tkhd", 0, 3)
        .u32(0)
        .u32(0)
        .u32(TRACK)
        .u32(0)
        .u32(0)
        .zeros(8)
        .u16(0)
        .u16(0)
        .u16(0)
        .u16(0);
    for value in matrix(track.rotation, track.width, track.height) {
        atom.u32(value as u32);
    }
    atom.u32(track.width << 16).u32(track.height << 16).end();

    atom.begin(b"mdia");
    atom.full(b"mdhd", 0, 0)
        .u32(0)
        .u32(0)
        .u32(TIMESCALE)
        .u32(0)
        // Undetermined language.
        .u16(0x55c4)
        .u16(0)
        .end();
    atom.full(b"hdlr", 0, 0)
        .u32(0)
        .bytes(b"vide")
        .zeros(12)
        .bytes(b"braun video\0")
        .end();
    atom.begin(b"minf");
    atom.full(b"vmhd", 0, 1).zeros(8).end();
    atom.begin(b"dinf");
    atom.full(b"dref", 0, 0).u32(1);
    atom.full(b"url ", 0, 1).end();
    atom.end().end();

    atom.begin(b"stbl");
    atom.full(b"stsd", 0, 0).u32(1);
    atom.begin(brand)
        .zeros(6)
        .u16(1)
        .zeros(16)
        .u16(track.width as u16)
        .u16(track.height as u16)
        .u32(0x0048_0000)
        .u32(0x0048_0000)
        .u32(0)
        .u16(1);
    let mut name = [0u8; 32];
    name[0] = 5;
    name[1..6].copy_from_slice(b"braun");
    atom.bytes(&name).u16(0x18).u16(0xffff);
    match track.codec {
        Codec::H264 => avcc(&mut atom, &headers[0], &headers[1]),
        Codec::Hevc => hvcc(&mut atom, &headers[0], &headers[1], &headers[2]),
    }
    // BT.709, limited range: what braun's NV12 is.
    atom.begin(b"colr")
        .bytes(b"nclx")
        .u16(1)
        .u16(1)
        .u16(1)
        .u8(0)
        .end();
    atom.end().end();
    atom.full(b"stts", 0, 0).u32(0).end();
    atom.full(b"stsc", 0, 0).u32(0).end();
    atom.full(b"stsz", 0, 0).u32(0).u32(0).end();
    atom.full(b"stco", 0, 0).u32(0).end();
    atom.end().end().end().end();

    atom.begin(b"mvex");
    atom.full(b"trex", 0, 0)
        .u32(TRACK)
        .u32(1)
        .u32(0)
        .u32(0)
        .u32(0)
        .end();
    atom.end().end();
    Ok(atom.data)
}

/// A fragment waiting for its end: its samples, each with its duration
/// once the next is known.
struct Sample {
    data: Vec<u8>,
    pts_us: i64,
    key: bool,
}

/// Writes one video track as fragmented MP4 to `out`.
pub struct Writer<W: Write> {
    out: W,
    track: Track,
    started: bool,
    first_us: i64,
    /// Decode time of the fragment's first sample, in media units.
    decoded: u64,
    sequence: u32,
    samples: Vec<Sample>,
    /// The last sample's duration, for a last sample without a next.
    last_duration: u32,
    pub frames: u64,
    pub bytes: u64,
}

impl<W: Write> Writer<W> {
    pub fn new(out: W, track: Track) -> Self {
        Self {
            out,
            track,
            started: false,
            first_us: 0,
            decoded: 0,
            sequence: 0,
            samples: Vec::new(),
            last_duration: TIMESCALE / 30,
            frames: 0,
            bytes: 0,
        }
    }

    fn ticks(&self, pts_us: i64) -> u64 {
        ((pts_us - self.first_us).max(0) as u64 * TIMESCALE as u64 + 500_000) / 1_000_000
    }

    /// Adds `packet`, with the encoder's parameter sets `headers`. The
    /// file starts at the first key frame: anything before it is dropped.
    pub fn add(&mut self, packet: Packet, headers: &[Vec<u8>]) -> io::Result<()> {
        if !self.started {
            if !packet.key {
                return Ok(());
            }
            let head = header(&self.track, headers)?;
            self.write(&head)?;
            self.started = true;
            self.first_us = packet.pts_us;
        }
        if let Some(first) = self.samples.first() {
            let span = packet.pts_us - first.pts_us;
            if (packet.key && span >= FRAGMENT_US - FRAGMENT_MARGIN_US) || span >= 4 * FRAGMENT_US {
                self.flush(Some(packet.pts_us))?;
            }
        }
        self.samples.push(Sample {
            data: packet.data,
            pts_us: packet.pts_us,
            key: packet.key,
        });
        Ok(())
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.out.write_all(bytes)?;
        self.bytes += bytes.len() as u64;
        Ok(())
    }

    /// Writes the samples held as a fragment; `next_us` is when the sample
    /// after them starts, if one does.
    fn flush(&mut self, next_us: Option<i64>) -> io::Result<()> {
        if self.samples.is_empty() {
            return Ok(());
        }
        let samples = std::mem::take(&mut self.samples);
        let mut durations = Vec::with_capacity(samples.len());
        let mut at = self.decoded;
        for index in 0..samples.len() {
            let end = match samples.get(index + 1) {
                Some(next) => Some(next.pts_us),
                None => next_us,
            };
            let duration = match end {
                Some(end) => (self.ticks(end).max(at + 1) - at) as u32,
                None => self.last_duration,
            };
            self.last_duration = duration;
            at += duration as u64;
            durations.push(duration);
        }

        self.sequence += 1;
        let mut atom = Atom::new();
        atom.begin(b"moof");
        atom.full(b"mfhd", 0, 0).u32(self.sequence).end();
        atom.begin(b"traf");
        // default-base-is-moof
        atom.full(b"tfhd", 0, 0x02_0000).u32(TRACK).end();
        atom.full(b"tfdt", 1, 0).u64(self.decoded).end();
        // data offset, sample duration, size and flags
        atom.full(b"trun", 0, 0x000_0701).u32(samples.len() as u32);
        let offset_at = atom.data.len();
        atom.u32(0);
        for (sample, duration) in samples.iter().zip(&durations) {
            atom.u32(*duration)
                .u32(sample.data.len() as u32)
                .u32(if sample.key { SYNC } else { NON_SYNC });
        }
        atom.end().end().end();
        let payload: usize = samples.iter().map(|sample| sample.data.len()).sum();
        let offset = (atom.data.len() + 8) as u32;
        atom.data[offset_at..offset_at + 4].copy_from_slice(&offset.to_be_bytes());
        atom.u32((payload + 8) as u32).bytes(b"mdat");
        self.write(&atom.data)?;
        for sample in &samples {
            self.write(&sample.data)?;
        }
        self.decoded = at;
        self.frames += samples.len() as u64;
        Ok(())
    }

    /// Writes what is held and hands back the output, the frames and the
    /// bytes written.
    pub fn finish(mut self) -> io::Result<(W, u64, u64)> {
        self.flush(None)?;
        self.out.flush()?;
        Ok((self.out, self.frames, self.bytes))
    }

    /// Whether the file has begun: a key frame came.
    pub fn started(&self) -> bool {
        self.started
    }
}

#[cfg(test)]
mod tests {
    use super::{Track, Writer, matrix};
    use crate::encode::{Codec, Packet};

    fn boxes(mut data: &[u8]) -> Vec<(String, usize)> {
        let mut found = Vec::new();
        while data.len() >= 8 {
            let size = u32::from_be_bytes(data[..4].try_into().unwrap()) as usize;
            found.push((String::from_utf8_lossy(&data[4..8]).into_owned(), size));
            data = &data[size..];
        }
        found
    }

    #[test]
    fn fragments() {
        let track = Track {
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            rotation: 90,
        };
        let headers = vec![vec![0x67, 100, 0, 40, 0xac], vec![0x68, 0xee, 0x3c, 0x80]];
        let mut writer = Writer::new(Vec::new(), track);
        for frame in 0..75i64 {
            let packet = Packet {
                data: vec![0, 0, 0, 2, if frame % 30 == 0 { 0x65 } else { 0x41 }, 0],
                pts_us: 5_000_000 + frame * 33_333,
                key: frame % 30 == 0,
            };
            writer.add(packet, &headers).unwrap();
        }
        let (out, frames, bytes) = writer.finish().unwrap();
        assert_eq!(bytes, out.len() as u64);
        assert_eq!(frames, 75);
        let kinds: Vec<String> = boxes(&out).into_iter().map(|(kind, _)| kind).collect();
        assert_eq!(
            kinds,
            [
                "ftyp", "moov", "moof", "mdat", "moof", "mdat", "moof", "mdat"
            ]
        );
    }

    #[test]
    fn matrices() {
        assert_eq!(matrix(0, 4, 3)[0], 0x1_0000);
        assert_eq!(matrix(90, 4, 3)[6], 3 << 16);
        assert_eq!(matrix(270, 4, 3)[7], 4 << 16);
    }
}
