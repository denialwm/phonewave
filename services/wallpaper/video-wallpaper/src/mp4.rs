//! The video track of an MP4 or QuickTime file: its codec, size, frame rate,
//! which way up it stands, and where each sample lies, read from the `moov`
//! box. Samples are read from the file one at a time and rewritten as an
//! Annex B stream, which every decoder here takes.
//!
//! Every count and size in the file is checked against what the file holds
//! before anything is allocated or read for it.

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::time::Duration;

use crate::refusal::Refusal;
use crate::transform::Transform;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
}

impl Codec {
    /// The name people know it by.
    pub fn name(self) -> &'static str {
        match self {
            Self::H264 => "H.264",
            Self::Hevc => "HEVC",
        }
    }
}

/// The matrix that makes RGB of a stream's YCbCr.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Matrix {
    Bt601,
    Bt709,
    Bt2020,
}

/// What a stream or its file says of its colors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Color {
    pub matrix: Option<Matrix>,
    pub full_range: Option<bool>,
}

impl Color {
    /// This, and what `other` says where this is silent.
    pub fn or(self, other: Self) -> Self {
        Self {
            matrix: self.matrix.or(other.matrix),
            full_range: self.full_range.or(other.full_range),
        }
    }

    /// What Denial takes for a `width` by `height` buffer nobody describes:
    /// BT.709 from HD up, BT.601 below, narrow range.
    pub fn assumed((width, height): (u32, u32)) -> (Matrix, bool) {
        let hd = width.min(height) >= 720 || width.max(height) >= 1280;
        (if hd { Matrix::Bt709 } else { Matrix::Bt601 }, false)
    }

    /// The matrix and whether the range is full, for a buffer of `size`.
    pub fn resolve(self, size: (u32, u32)) -> (Matrix, bool) {
        let (matrix, full_range) = Self::assumed(size);
        (
            self.matrix.unwrap_or(matrix),
            self.full_range.unwrap_or(full_range),
        )
    }
}

/// How a stream this can play is coded.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Coding {
    codec: Codec,
    /// The codec's own profile number; None when only the stream has it.
    profile: Option<u8>,
    width: u32,
    height: u32,
    color: Color,
    /// Bytes in each NAL unit's length prefix.
    length_size: usize,
    /// The parameter sets, as Annex B.
    parameter_sets: Vec<u8>,
}

/// The samples an edit list leaves.
struct Cut {
    /// The samples to decode, from one that needs no other.
    first: usize,
    end: usize,
    /// Which samples show, by index.
    shown: Vec<bool>,
}

pub struct Track {
    file: File,
    pub codec: Codec,
    pub profile: Option<u8>,
    /// The picture's size as it is stored.
    pub width: u32,
    pub height: u32,
    /// How it stands upright.
    pub transform: Transform,
    /// What the file says of the colors.
    pub color: Color,
    /// The mean sample duration.
    pub frame_interval: Duration,
    /// Sample offsets and sizes in the file, in decode order.
    samples: Vec<(u64, u32)>,
    cut: Option<Cut>,
    /// The largest sample.
    max_sample: usize,
    /// Bytes in each NAL unit's length prefix.
    length_size: usize,
    /// The parameter sets, as Annex B.
    parameter_sets: Vec<u8>,
}

const START_CODE: [u8; 4] = [0, 0, 0, 1];

/// The largest `moov` read into memory: hours of video have a few megabytes.
const MAX_MOOV: u64 = 64 << 20;
/// The most samples: 18 hours at 60 frames a second.
const MAX_SAMPLES: usize = 4_000_000;
/// The largest sample, many times a 4K key frame.
const MAX_SAMPLE: u32 = 32 << 20;
/// Boxes at the top of a file to look through for the `moov`.
const MAX_TOP_BOXES: usize = 4096;

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

/// The boxes in `data`: (type, body).
fn boxes(mut data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    std::iter::from_fn(move || {
        if data.len() < 8 {
            return None;
        }
        let size = u32::from_be_bytes(data[0..4].try_into().unwrap()) as u64;
        let kind: [u8; 4] = data[4..8].try_into().unwrap();
        let (header, size) = match size {
            0 => (8, data.len() as u64),
            1 if data.len() >= 16 => (16, u64::from_be_bytes(data[8..16].try_into().unwrap())),
            _ => (8, size),
        };
        if size < header || size > data.len() as u64 {
            return None;
        }
        let body = &data[header as usize..size as usize];
        data = &data[size as usize..];
        Some((kind, body))
    })
}

fn child<'a>(data: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(data).find(|(k, _)| k == kind).map(|(_, body)| body)
}

fn descend<'a>(data: &'a [u8], kinds: &[&[u8; 4]]) -> Option<&'a [u8]> {
    kinds.iter().try_fold(data, |data, kind| child(data, kind))
}

/// Reads a box's fields in order; a box that ends early is a damaged file.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn of(data: &'a [u8], kind: &[u8; 4]) -> Result<Self, Refusal> {
        child(data, kind).map(Self).ok_or(Refusal::Damaged)
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], Refusal> {
        let (head, tail) = self.0.split_at_checked(n).ok_or(Refusal::Damaged)?;
        self.0 = tail;
        Ok(head)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N], Refusal> {
        Ok(self.take(N)?.try_into().unwrap())
    }
    fn u8(&mut self) -> Result<u8, Refusal> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, Refusal> {
        self.array().map(u16::from_be_bytes)
    }
    fn u32(&mut self) -> Result<u32, Refusal> {
        self.array().map(u32::from_be_bytes)
    }
    /// A table: its version and flags, its count, then that many entries of
    /// `N` bytes, which must all be there.
    fn table<const N: usize>(&mut self) -> Result<&'a [[u8; N]], Refusal> {
        self.take(4)?;
        let count = self.u32()? as usize;
        let bytes = count.checked_mul(N).ok_or(Refusal::Damaged)?;
        Ok(self.take(bytes)?.as_chunks::<N>().0)
    }
    /// Skips a `mvhd`, `tkhd` or `mdhd` to past its two dates, which are
    /// longer from version 1 on. Returns whether they are.
    fn dates(&mut self) -> Result<bool, Refusal> {
        let long = self.u8()? >= 1;
        self.take(3 + if long { 16 } else { 8 })?;
        Ok(long)
    }
    /// The turning part of a transformation matrix.
    fn matrix(&mut self) -> Result<[i64; 4], Refusal> {
        let fields = self.take(36)?.as_chunks::<4>().0;
        // 16.16 numbers; the lowest bits only guard a product's range.
        Ok([0, 1, 3, 4].map(|at| i64::from(i32::from_be_bytes(fields[at]) >> 8)))
    }
}

fn word(entry: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(entry[4 * at..4 * at + 4].try_into().unwrap())
}

/// The `moov` box's body, read from the file's top level, wherever it is.
fn read_moov(file: &File, length: u64) -> Result<Vec<u8>, Refusal> {
    let read = |bytes: &mut [u8], offset| {
        file.read_exact_at(bytes, offset)
            .map_err(|error| Refusal::of_file(&error))
    };
    let mut offset = 0u64;
    let mut known = false;
    for _ in 0..MAX_TOP_BOXES {
        if length - offset < 8 {
            break;
        }
        let mut header = [0u8; 16];
        read(&mut header[..8], offset)?;
        let kind: &[u8; 4] = &header[4..8].try_into().unwrap();
        // The first box tells such a file from any other.
        known |= matches!(
            kind,
            b"ftyp" | b"moov" | b"mdat" | b"wide" | b"free" | b"skip" | b"pnot" | b"styp"
        );
        if !known {
            return Err(Refusal::NotAVideo);
        }
        let mut size = u64::from(u32::from_be_bytes(header[0..4].try_into().unwrap()));
        let mut header_size = 8;
        if size == 1 {
            if length - offset < 16 {
                break;
            }
            read(&mut header[8..16], offset + 8)?;
            size = u64::from_be_bytes(header[8..16].try_into().unwrap());
            header_size = 16;
        } else if size == 0 {
            size = length - offset;
        }
        if size < header_size || size > length - offset {
            break;
        }
        if kind == b"moov" {
            if size > MAX_MOOV {
                return Err(Refusal::TooLong);
            }
            let mut body = vec![0u8; (size - header_size) as usize];
            read(&mut body, offset + header_size)?;
            return Ok(body);
        }
        offset += size;
    }
    if known {
        Err(Refusal::Damaged)
    } else {
        Err(Refusal::NotAVideo)
    }
}

/// Length-prefixed parameter sets as Annex B.
fn annex_b_sets(reader: &mut Reader, count: usize, out: &mut Vec<u8>) -> Result<(), Refusal> {
    for _ in 0..count {
        let length = reader.u16()? as usize;
        out.extend_from_slice(&START_CODE);
        out.extend_from_slice(reader.take(length)?);
    }
    Ok(())
}

/// The profile, bit depth and whether chroma is 4:2:0, from the first H.264
/// sequence parameter set in `sets`.
fn h264_coding(sets: &[u8]) -> Option<(u8, u8, bool)> {
    // Past the start code and the unit's header.
    let sps = sets.get(5..)?;
    let profile = *sps.first()?;
    let constraints = *sps.get(1)?;
    // Constrained Baseline is what every decoder takes of Baseline.
    let profile = if profile == 66 && constraints & 0x40 != 0 {
        CONSTRAINED_BASELINE
    } else {
        profile
    };
    if ![100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135].contains(&profile) {
        return Some((profile, 8, true));
    }
    // The fields asked for lie in its first bytes.
    let mut bytes = Vec::with_capacity(32);
    for &byte in sps.get(3..)?.iter().take(32) {
        // An emulation prevention byte.
        if byte == 3 && bytes.ends_with(&[0, 0]) {
            continue;
        }
        bytes.push(byte);
    }
    let mut at = 0;
    let mut bit = || {
        let bit = bytes.get(at / 8).map(|byte| byte >> (7 - at % 8) & 1);
        at += 1;
        bit
    };
    let mut golomb = || {
        let mut zeros = 0;
        while bit()? == 0 {
            zeros += 1;
            if zeros > 16 {
                return None;
            }
        }
        (0..zeros)
            .try_fold(1u32, |value, _| Some(value << 1 | u32::from(bit()?)))
            .map(|value| value - 1)
    };
    let _id = golomb()?;
    let chroma = golomb()?;
    if chroma == 3 {
        return Some((profile, 8, false));
    }
    let depth = golomb()?.max(golomb()?).min(8) as u8 + 8;
    Some((profile, depth, chroma <= 1))
}

/// Not a number H.264 gives: Baseline with the constraint that makes it part
/// of Main.
pub const CONSTRAINED_BASELINE: u8 = 1;

/// The colors a `colr` box names.
fn color(children: &[u8]) -> Color {
    let Some(colr) = child(children, b"colr") else {
        return Color::default();
    };
    let ranged = colr.starts_with(b"nclx");
    if !ranged && !colr.starts_with(b"nclc") {
        return Color::default();
    }
    Color {
        matrix: colr.get(8..10).and_then(|matrix| match matrix {
            [0, 1] => Some(Matrix::Bt709),
            [0, 5 | 6] => Some(Matrix::Bt601),
            [0, 9] => Some(Matrix::Bt2020),
            _ => None,
        }),
        full_range: colr
            .get(10)
            .filter(|_| ranged)
            .map(|flags| flags & 0x80 != 0),
    }
}

/// What people call the codec of a sample entry this does not play.
fn codec_name(kind: &[u8; 4]) -> String {
    match kind {
        b"av01" => "AV1",
        b"vp08" => "VP8",
        b"vp09" => "VP9",
        b"vvc1" | b"vvi1" => "H.266",
        b"dvh1" | b"dvhe" | b"dvav" | b"dva1" => "Dolby Vision",
        b"mp4v" => "MPEG-4",
        b"s263" | b"h263" => "H.263",
        b"jpeg" | b"mjpa" | b"mjpb" => "Motion JPEG",
        b"ap4h" | b"ap4x" | b"apch" | b"apcn" | b"apcs" | b"apco" => "ProRes",
        b"encv" => "Encrypted",
        _ => {
            return String::from_utf8_lossy(kind)
                .trim()
                .replace(|c: char| !c.is_ascii_alphanumeric(), "?");
        }
    }
    .into()
}

/// How the samples of the sample entry called `kind` are coded, when it is
/// 8-bit 4:2:0 H.264 or HEVC.
fn sample_entry(kind: &[u8; 4], entry: &[u8]) -> Result<Coding, Refusal> {
    let codec = match kind {
        b"avc1" | b"avc3" => Codec::H264,
        b"hvc1" | b"hev1" => Codec::Hevc,
        other => return Err(Refusal::Codec(codec_name(other))),
    };
    // A visual sample entry's fixed part is 78 bytes.
    let mut fixed = Reader(entry);
    fixed.take(24)?;
    let width = u32::from(fixed.u16()?);
    let height = u32::from(fixed.u16()?);
    fixed.take(50)?;
    let children = fixed.0;
    if width == 0 || height == 0 {
        return Err(Refusal::Damaged);
    }
    let mut sets = Vec::new();
    let (length_size, profile, bit_depth, subsampled) = match codec {
        Codec::H264 => {
            let mut avcc = Reader::of(children, b"avcC")?;
            avcc.take(4)?;
            let length_size = (avcc.u8()? & 3) as usize + 1;
            let sps = (avcc.u8()? & 0x1f) as usize;
            annex_b_sets(&mut avcc, sps, &mut sets)?;
            let coding = h264_coding(&sets);
            let pps = avcc.u8()? as usize;
            annex_b_sets(&mut avcc, pps, &mut sets)?;
            // Without a set here the stream has it, and the decoder judges.
            let (profile, depth, subsampled) = coding
                .map_or((None, 8, true), |(profile, depth, subsampled)| {
                    (Some(profile), depth, subsampled)
                });
            (length_size, profile, depth, subsampled)
        }
        Codec::Hevc => {
            let mut hvcc = Reader::of(children, b"hvcC")?;
            let header = hvcc.take(21)?;
            let depth = (header[17] & 7).max(header[18] & 7) + 8;
            let length_size = (hvcc.u8()? & 3) as usize + 1;
            let arrays = hvcc.u8()?;
            for _ in 0..arrays {
                hvcc.u8()?;
                let count = hvcc.u16()? as usize;
                annex_b_sets(&mut hvcc, count, &mut sets)?;
            }
            (
                length_size,
                Some(header[1] & 0x1f),
                depth,
                header[16] & 3 <= 1,
            )
        }
    };
    if bit_depth > 8 {
        return Err(Refusal::BitDepth(bit_depth));
    }
    if !subsampled {
        return Err(Refusal::Chroma);
    }
    Ok(Coding {
        codec,
        profile,
        width,
        height,
        color: color(children),
        length_size,
        parameter_sets: sets,
    })
}

/// Each sample's offset and size, from the sample table of a file of
/// `length` bytes, and which of the sample entries describes them all.
fn sample_locations(stbl: &[u8], length: u64) -> Result<(Vec<(u64, u32)>, usize), Refusal> {
    let mut stsz = Reader::of(stbl, b"stsz")?;
    stsz.take(4)?;
    let uniform = stsz.u32()?;
    let count = stsz.u32()? as usize;
    if count > MAX_SAMPLES {
        return Err(Refusal::TooLong);
    }
    let sizes = if uniform == 0 {
        stsz.take(4 * count)?.as_chunks::<4>().0
    } else {
        &[]
    };
    let size = |sample: usize| match uniform {
        0 => u32::from_be_bytes(sizes[sample]),
        uniform => uniform,
    };

    let short = child(stbl, b"stco").map(|stco| Reader(stco).table::<4>());
    let long = match short {
        None => Some(Reader::of(stbl, b"co64")?.table::<8>()?),
        Some(_) => None,
    };
    let short = short.transpose()?.unwrap_or_default();
    let chunks = short
        .iter()
        .map(|offset| u64::from(u32::from_be_bytes(*offset)))
        .chain(
            long.unwrap_or_default()
                .iter()
                .map(|offset| u64::from_be_bytes(*offset)),
        );

    // First chunk, samples in each, sample entry.
    let mut runs = Reader::of(stbl, b"stsc")?
        .table::<12>()?
        .iter()
        .map(|run| [0, 1, 2].map(|at| word(run, at)))
        .peekable();
    let entry = runs.peek().map_or(1, |run| run[2]);
    let mut per_chunk = 0;
    let mut locations = Vec::with_capacity(count);
    for (chunk, mut offset) in (1u32..).zip(chunks) {
        while let Some([_, samples, described_by]) = runs.next_if(|run| run[0] <= chunk) {
            if described_by != entry {
                return Err(Refusal::FormatChanges);
            }
            per_chunk = samples;
        }
        for _ in 0..per_chunk {
            if locations.len() == count {
                break;
            }
            let size = size(locations.len());
            if size > MAX_SAMPLE || offset > length || u64::from(size) > length - offset {
                return Err(Refusal::Damaged);
            }
            locations.push((offset, size));
            offset += u64::from(size);
        }
    }
    if locations.len() != count {
        return Err(Refusal::Damaged);
    }
    Ok((locations, (entry as usize).saturating_sub(1)))
}

/// The mean sample duration from `stts`, in the track's time scale.
fn mean_duration(stbl: &[u8], timescale: u32) -> Result<Duration, Refusal> {
    let (mut samples, mut total) = (0u128, 0u128);
    for entry in Reader::of(stbl, b"stts")?.table::<8>()? {
        let (count, delta) = (word(entry, 0), word(entry, 1));
        samples += u128::from(count);
        total += u128::from(count) * u128::from(delta);
    }
    if samples == 0 || total == 0 || timescale == 0 {
        return Ok(Duration::from_micros(33_333));
    }
    let nanoseconds = total * 1_000_000_000 / (samples * u128::from(timescale));
    // Between a thousand frames a second and one a minute.
    Ok(Duration::from_nanos(
        nanoseconds.clamp(1_000_000, 60_000_000_000) as u64,
    ))
}

/// The stretches of the track its edit list plays, in the track's time
/// scale: from, to.
fn edits(trak: &[u8], timescale: u32, movie_timescale: u32) -> Result<Vec<(i128, i128)>, Refusal> {
    let Some(elst) = descend(trak, &[b"edts", b"elst"]) else {
        return Ok(Vec::new());
    };
    let long = elst.first().is_some_and(|version| *version >= 1);
    let entries: Vec<(u64, i64)> = if long {
        Reader(elst)
            .table::<20>()?
            .iter()
            .map(|entry| {
                (
                    u64::from_be_bytes(entry[..8].try_into().unwrap()),
                    i64::from_be_bytes(entry[8..16].try_into().unwrap()),
                )
            })
            .collect()
    } else {
        Reader(elst)
            .table::<12>()?
            .iter()
            .map(|entry| (u64::from(word(entry, 0)), i64::from(word(entry, 1) as i32)))
            .collect()
    };
    Ok(entries
        .into_iter()
        // A negative time is a pause before the video starts.
        .filter(|(_, from)| *from >= 0)
        .map(|(duration, from)| {
            let from = i128::from(from);
            let to = if duration == 0 || movie_timescale == 0 {
                i128::MAX
            } else {
                from + i128::from(duration) * i128::from(timescale) / i128::from(movie_timescale)
            };
            (from, to)
        })
        .collect())
}

/// Every sample's presentation time and duration, `count` of them.
fn sample_times(stbl: &[u8], count: usize) -> Result<Vec<(i64, u32)>, Refusal> {
    let mut times = Vec::with_capacity(count);
    let mut time = 0i64;
    for entry in Reader::of(stbl, b"stts")?.table::<8>()? {
        let (samples, delta) = (word(entry, 0) as usize, word(entry, 1));
        for _ in 0..samples.min(count - times.len()) {
            times.push((time, delta));
            time += i64::from(delta);
        }
    }
    // Samples past the table all come at its end.
    times.resize(count, (time, 0));
    if let Some(ctts) = child(stbl, b"ctts") {
        let mut sample = 0;
        for entry in Reader(ctts).table::<8>()? {
            let (samples, offset) = (word(entry, 0) as usize, word(entry, 1) as i32);
            let samples = samples.min(count - sample);
            for (time, _) in &mut times[sample..sample + samples] {
                *time += i64::from(offset);
            }
            sample += samples;
        }
    }
    Ok(times)
}

/// What `edits` leave of the samples; None when they all show.
fn cut(
    edits: &[(i128, i128)],
    times: &[(i64, u32)],
    is_sync: impl Fn(usize) -> bool,
) -> Option<Cut> {
    if edits.is_empty() {
        return None;
    }
    // By a sample's middle: an edit is rounded to a coarser clock.
    let shown: Vec<bool> = times
        .iter()
        .map(|&(time, duration)| {
            let middle = 2 * i128::from(time) + i128::from(duration);
            edits
                .iter()
                .any(|&(from, to)| middle >= 2 * from && middle < to.saturating_mul(2))
        })
        .collect();
    let earliest = shown.iter().position(|shown| *shown)?;
    if shown.iter().all(|shown| *shown) {
        return None;
    }
    let end = shown.iter().rposition(|shown| *shown)? + 1;
    let start = times
        .iter()
        .zip(&shown)
        .filter(|(_, shown)| **shown)
        .map(|((time, _), _)| *time)
        .min()?;
    // Pictures before a key frame in time may need ones before it in the
    // stream, so the key frame is no later than the first that shows.
    let first = (0..=earliest)
        .rev()
        .find(|&sample| is_sync(sample) && times[sample].0 <= start)
        .unwrap_or(0);
    Some(Cut { first, end, shown })
}

/// How the track stands, by its matrix and the movie's, and whether it is
/// switched on.
fn transform(trak: &[u8], movie: [i64; 4]) -> Result<(Transform, bool), Refusal> {
    let mut tkhd = Reader::of(trak, b"tkhd")?;
    let enabled = tkhd.0.get(3).is_some_and(|flags| flags & 1 != 0);
    let long = tkhd.dates()?;
    // Track, duration, layer and volume.
    tkhd.take(if long { 16 } else { 12 } + 16)?;
    let [a, b, c, d] = tkhd.matrix()?;
    let [ma, mb, mc, md] = movie;
    let matrix = [
        a * ma + b * mc,
        a * mb + b * md,
        c * ma + d * mc,
        c * mb + d * md,
    ];
    Ok((Transform::of_matrix(matrix), enabled))
}

impl Track {
    /// Opens the video at `path`: the first of its video tracks that can
    /// play, one that is switched on before one that is not.
    pub fn open(path: &Path) -> Result<Self, Refusal> {
        // Opening a pipe would wait for its other end.
        let metadata = std::fs::metadata(path).map_err(|error| Refusal::of_file(&error))?;
        if !metadata.is_file() {
            return Err(Refusal::NotAVideo);
        }
        let file = File::open(path).map_err(|error| Refusal::of_file(&error))?;
        let length = metadata.len();
        let moov = read_moov(&file, length)?;

        let mut mvhd = Reader::of(&moov, b"mvhd")?;
        let long = mvhd.dates()?;
        let movie_timescale = mvhd.u32()?;
        // Duration, rate and volume.
        mvhd.take(if long { 8 } else { 4 } + 16)?;
        let movie_matrix = match mvhd.matrix()? {
            [0, 0, 0, 0] => [256, 0, 0, 256],
            matrix => matrix,
        };
        let fragmented = child(&moov, b"mvex").is_some();

        let mut disabled = None;
        let mut refusal = None;
        for (_, trak) in boxes(&moov).filter(|(kind, _)| kind == b"trak") {
            let video = descend(trak, &[b"mdia", b"hdlr"])
                .and_then(|hdlr| hdlr.get(8..12))
                .is_some_and(|handler| handler == b"vide");
            if !video {
                continue;
            }
            let track = transform(trak, movie_matrix).and_then(|(transform, enabled)| {
                let file = file.try_clone().map_err(|error| Refusal::of_file(&error))?;
                Self::read(file, length, trak, movie_timescale, transform, fragmented)
                    .map(|track| (track, enabled))
            });
            match track {
                Ok((track, true)) => return Ok(track),
                Ok((track, false)) => disabled = disabled.or(Some(track)),
                // The first track's reason is the video's.
                Err(error) => refusal = refusal.or(Some(error)),
            }
        }
        disabled.ok_or(refusal.unwrap_or(Refusal::NoVideo))
    }

    fn read(
        file: File,
        length: u64,
        trak: &[u8],
        movie_timescale: u32,
        transform: Transform,
        fragmented: bool,
    ) -> Result<Self, Refusal> {
        let mdia = child(trak, b"mdia").ok_or(Refusal::Damaged)?;
        let mut mdhd = Reader::of(mdia, b"mdhd")?;
        mdhd.dates()?;
        let timescale = mdhd.u32()?;
        let stbl = descend(mdia, &[b"minf", b"stbl"]).ok_or(Refusal::Damaged)?;
        // Version and flags, entry count, then the entries.
        let mut stsd = Reader::of(stbl, b"stsd")?;
        stsd.take(8)?;
        let (mut samples, entry) = sample_locations(stbl, length)?;
        let (kind, entry) = boxes(stsd.0).nth(entry).ok_or(Refusal::Damaged)?;
        let coding = sample_entry(&kind, entry)?;
        // The movie's own table holds the first fragment at most.
        if fragmented {
            return Err(Refusal::Fragmented);
        }
        if samples.is_empty() {
            return Err(Refusal::Damaged);
        }
        let mut frame_interval = mean_duration(stbl, timescale)?;

        let edits = edits(trak, timescale, movie_timescale)?;
        let mut cut = if edits.is_empty() {
            None
        } else {
            // Without a table every sample is a key frame.
            let sync = child(stbl, b"stss")
                .map(|stss| Reader(stss).table::<4>())
                .transpose()?;
            cut(&edits, &sample_times(stbl, samples.len())?, |sample| {
                sync.is_none_or(|sync| {
                    // One-based and rising.
                    sync.binary_search_by_key(&(sample as u32 + 1), |at| u32::from_be_bytes(*at))
                        .is_ok()
                })
            })
        };
        // An empty sample repeats the picture before it; to a decoder it
        // would be the end of the stream.
        if samples.iter().any(|(_, size)| *size == 0) {
            if let Some(cut) = &mut cut {
                let empty = |range: &[(u64, u32)]| range.iter().filter(|(_, s)| *s == 0).count();
                let (first, end) = (cut.first, cut.end);
                cut.first -= empty(&samples[..first]);
                cut.end -= empty(&samples[..end]);
                let mut sizes = samples.iter().map(|(_, size)| *size);
                cut.shown.retain(|_| sizes.next() != Some(0));
            }
            let all = samples.len();
            samples.retain(|(_, size)| *size != 0);
            frame_interval = frame_interval.mul_f64(all as f64 / samples.len().max(1) as f64);
            if samples.is_empty() || cut.as_ref().is_some_and(|cut| cut.first >= cut.end) {
                return Err(Refusal::Damaged);
            }
        }

        let max_sample = samples.iter().map(|(_, size)| *size).max().unwrap_or(0);
        Ok(Self {
            file,
            codec: coding.codec,
            profile: coding.profile,
            width: coding.width,
            height: coding.height,
            transform,
            color: coding.color,
            frame_interval,
            samples,
            cut,
            max_sample: max_sample as usize,
            length_size: coding.length_size,
            parameter_sets: coding.parameter_sets,
        })
    }

    /// The size it shows at, upright.
    pub fn upright_size(&self) -> (u32, u32) {
        self.transform.size((self.width, self.height))
    }

    /// How many frames show.
    pub fn frames(&self) -> usize {
        match &self.cut {
            Some(cut) => cut.shown.iter().filter(|shown| **shown).count(),
            None => self.samples.len(),
        }
    }

    /// The samples to decode, over and over.
    pub fn range(&self) -> std::ops::Range<usize> {
        match &self.cut {
            Some(cut) => cut.first..cut.end,
            None => 0..self.samples.len(),
        }
    }

    /// Whether the picture of sample `index` shows, or only helps decode
    /// others.
    pub fn shows(&self, index: usize) -> bool {
        self.cut
            .as_ref()
            .is_none_or(|cut| cut.shown.get(index).copied().unwrap_or(true))
    }

    /// The sample to decode at `position` of an endless loop over `range`.
    pub fn sample(&self, position: u64) -> usize {
        let range = self.range();
        range.start + (position % range.len() as u64) as usize
    }

    /// A time for a position of that loop, in microseconds, that a decoder
    /// hands back with the picture.
    pub fn timestamp(&self, position: u64) -> i64 {
        (u128::from(position) * self.frame_interval.as_nanos() / 1000) as i64
    }

    /// The position `timestamp` was made for.
    pub fn position(&self, timestamp: i64) -> u64 {
        let interval = self.frame_interval.as_nanos();
        ((timestamp.max(0) as u128 * 1000 + interval / 2) / interval) as u64
    }

    /// Room for any sample as Annex B, with the parameter sets.
    pub fn bitstream_size(&self) -> usize {
        self.max_sample * 2 + self.parameter_sets.len() + 4096
    }

    /// Writes sample `index` into `out` as Annex B, after the parameter sets
    /// when `with_sets`, using `scratch` to read it. Returns the length.
    pub fn annex_b(
        &self,
        index: usize,
        with_sets: bool,
        scratch: &mut Vec<u8>,
        out: &mut [u8],
    ) -> io::Result<usize> {
        let (offset, size) = self.samples[index];
        scratch.resize(size as usize, 0);
        self.file.read_exact_at(scratch, offset)?;
        let mut written = 0;
        let mut put = |bytes: &[u8]| -> io::Result<()> {
            let end = written + bytes.len();
            out.get_mut(written..end)
                .ok_or_else(|| invalid("sample larger than the bitstream buffer"))?
                .copy_from_slice(bytes);
            written = end;
            Ok(())
        };
        if with_sets {
            put(&self.parameter_sets)?;
        }
        let mut rest = &scratch[..];
        while rest.len() >= self.length_size {
            let length = rest[..self.length_size]
                .iter()
                .fold(0usize, |length, byte| length << 8 | *byte as usize);
            rest = &rest[self.length_size..];
            let nal = rest
                .get(..length)
                .ok_or_else(|| invalid("NAL unit runs past its sample"))?;
            put(&START_CODE)?;
            put(nal)?;
            rest = &rest[length..];
        }
        Ok(written)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mp4_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    /// A box of version 0 with `fields` after its flags.
    fn full_box(kind: &[u8; 4], fields: &[u32]) -> Vec<u8> {
        let mut body = vec![0; 4];
        body.extend(fields.iter().flat_map(|field| field.to_be_bytes()));
        mp4_box(kind, &body)
    }

    const UPRIGHT: [i32; 4] = [0x10000, 0, 0, 0x10000];

    /// A `mvhd` or `tkhd` around its matrix.
    fn header(kind: &[u8; 4], before: &[u32], [a, b, c, d]: [i32; 4]) -> Vec<u8> {
        let matrix = [a, b, 0, c, d, 0, 0, 0, 0x4000_0000].map(|value| value as u32);
        let mut out = full_box(kind, &[before, &matrix].concat());
        // Switched on.
        out[11] = 1;
        out
    }

    /// An H.264 sample entry, 64 by 32, with a parameter set of `profile`.
    fn avc1(profile: u8, sps: &[u8]) -> Vec<u8> {
        let mut body = vec![0; 78];
        body[24..28].copy_from_slice(&[0, 64, 0, 32]);
        let sps = [&[0x67, profile, 0, 30][..], sps].concat();
        let mut avcc = vec![1, profile, 0, 30, 0xff, 0xe1, 0, sps.len() as u8];
        avcc.extend(sps);
        avcc.extend([1, 0, 2, 0x68, 0]);
        body.extend(mp4_box(b"avcC", &avcc));
        body.extend(mp4_box(b"colr", b"nclx\0\x01\0\x01\0\x06\x80"));
        mp4_box(b"avc1", &body)
    }

    /// A track of six samples of ten bytes, the third to sixth in another
    /// order in time, with key frames at the first and the fourth.
    fn trak(handler: &[u8; 4], entry: &[u8], matrix: [i32; 4], edit: Option<[u32; 3]>) -> Vec<u8> {
        let mut stsd = vec![0, 0, 0, 0, 0, 0, 0, 1];
        stsd.extend(entry);
        let stbl = [
            mp4_box(b"stsd", &stsd),
            full_box(b"stts", &[1, 6, 100]),
            full_box(b"ctts", &[4, 2, 100, 1, 200, 1, 0, 2, 100]),
            full_box(b"stss", &[2, 1, 4]),
            full_box(b"stsz", &[10, 6]),
            full_box(b"stsc", &[1, 1, 6, 1]),
            full_box(b"stco", &[1, 8]),
        ]
        .concat();
        let mut hdlr = vec![0; 8];
        hdlr.extend(handler);
        let mdia = [
            full_box(b"mdhd", &[0, 0, 3000, 600]),
            mp4_box(b"hdlr", &hdlr),
            mp4_box(b"minf", &mp4_box(b"stbl", &stbl)),
        ]
        .concat();
        let mut body = header(b"tkhd", &[0, 0, 1, 0, 200, 0, 0, 0, 0], matrix);
        if let Some([duration, from, rate]) = edit {
            body.extend(mp4_box(
                b"edts",
                &full_box(b"elst", &[1, duration, from, rate]),
            ));
        }
        body.extend(mp4_box(b"mdia", &mdia));
        mp4_box(b"trak", &body)
    }

    /// Opens a file with the sixty bytes of samples first and `traks` last.
    fn open(name: &str, traks: &[Vec<u8>]) -> Result<Track, Refusal> {
        let mut moov = header(b"mvhd", &[0, 0, 1000, 200, 0, 0, 0, 0], UPRIGHT);
        moov.extend(traks.concat());
        let file = [mp4_box(b"mdat", &[0; 60]), mp4_box(b"moov", &moov)].concat();
        let path =
            std::env::temp_dir().join(format!("video-wallpaper-{}-{name}", std::process::id()));
        std::fs::write(&path, file).unwrap();
        let track = Track::open(&path);
        std::fs::remove_file(&path).unwrap();
        track
    }

    const HIGH: u8 = 100;
    /// Identifier 0 (1), 4:2:0 (010), 8 bits (1, 1), as Exp-Golomb codes.
    const EIGHT_BIT: &[u8] = &[0b1010_1100];

    #[test]
    fn a_phone_s_video_opens_upright() {
        let track = open(
            "upright",
            &[
                trak(b"soun", b"", UPRIGHT, None),
                trak(b"vide", &mp4_box(b"jpeg", &[0; 78]), UPRIGHT, None),
                trak(
                    b"vide",
                    &avc1(HIGH, EIGHT_BIT),
                    [0, 0x10000, -0x10000, 0],
                    None,
                ),
            ],
        )
        .unwrap();
        assert_eq!((track.width, track.height), (64, 32));
        assert_eq!(track.upright_size(), (32, 64));
        assert_eq!(track.profile, Some(HIGH));
        assert_eq!(track.color.matrix, Some(Matrix::Bt601));
        assert_eq!(track.color.full_range, Some(true));
        assert_eq!(track.frame_interval, Duration::from_nanos(33_333_333));
        assert_eq!((track.frames(), track.range()), (6, 0..6));
        let around = track.position(track.timestamp(1_000_003));
        assert_eq!((around, track.sample(around)), (1_000_003, 1));
    }

    #[test]
    fn what_does_not_play_says_why() {
        let refusal = |name: &str, entry: &[u8]| {
            open(name, &[trak(b"vide", entry, UPRIGHT, None)])
                .err()
                .unwrap()
        };
        // 10 bits (011, twice), then 4:2:2 (011).
        let ten = avc1(110, &[0b1010_0110, 0b1100_0000]);
        assert_eq!(refusal("ten", &ten), Refusal::BitDepth(10));
        let chroma = avc1(122, &[0b1011_1100]);
        assert_eq!(refusal("chroma", &chroma), Refusal::Chroma);
        let vp9 = mp4_box(b"vp09", &[0; 78]);
        assert_eq!(refusal("vp9", &vp9), Refusal::Codec("VP9".into()));
        assert_eq!(
            refusal("short", &mp4_box(b"avc1", &[0; 20])),
            Refusal::Damaged
        );
        assert_eq!(open("none", &[]).err(), Some(Refusal::NoVideo));
        assert_eq!(
            Track::open(Path::new("/nonexistent/a.mp4")).err(),
            Some(Refusal::Missing)
        );
        assert_eq!(
            Track::open(&std::env::temp_dir()).err(),
            Some(Refusal::NotAVideo)
        );
    }

    #[test]
    fn an_edit_list_shows_its_part_only() {
        let entry = avc1(HIGH, EIGHT_BIT);
        let cut =
            |name: &str, edit| open(name, &[trak(b"vide", &entry, UPRIGHT, Some(edit))]).unwrap();
        // The delay of reordered pictures leaves all of them.
        let whole = cut("whole", [200, 100, 0x10000]);
        assert_eq!((whole.range(), whole.frames()), (0..6, 6));
        // In time the samples lie at 100, 200, 400, 300, 500 and 600: from
        // 400 on, the third needs the first; the last does not show.
        let part = cut("part", [67, 400, 0x10000]);
        assert_eq!((part.range(), part.frames()), (0..5, 2));
        let shown: Vec<_> = (0..6).map(|sample| part.shows(sample)).collect();
        assert_eq!(shown, [false, false, true, false, true, false]);
        // The fourth is a key frame, and all that shows comes after it.
        let late = cut("late", [0, 500, 0x10000]);
        assert_eq!((late.range(), late.frames()), (3..6, 2));
        // An edit past the end shows the video as it is.
        assert_eq!(cut("past", [10, 90_000, 0x10000]).frames(), 6);
    }

    #[test]
    fn samples_follow_chunks() {
        // Two chunks: two samples, then one.
        let mut stbl = Vec::new();
        let mut stsz = vec![0; 4];
        stsz.extend(0u32.to_be_bytes());
        stsz.extend(3u32.to_be_bytes());
        for size in [10u32, 20, 30] {
            stsz.extend(size.to_be_bytes());
        }
        stbl.extend(mp4_box(b"stsz", &stsz));
        let mut stco = vec![0; 4];
        stco.extend(2u32.to_be_bytes());
        stco.extend(100u32.to_be_bytes());
        stco.extend(500u32.to_be_bytes());
        stbl.extend(mp4_box(b"stco", &stco));
        let mut stsc = vec![0; 4];
        stsc.extend(2u32.to_be_bytes());
        for value in [1u32, 2, 1, 2, 1, 1] {
            stsc.extend(value.to_be_bytes());
        }
        stbl.extend(mp4_box(b"stsc", &stsc));
        assert_eq!(
            sample_locations(&stbl, 530).unwrap(),
            (vec![(100, 10), (110, 20), (500, 30)], 0)
        );
        // The file ends inside the last one.
        assert_eq!(sample_locations(&stbl, 529), Err(Refusal::Damaged));
    }
}
