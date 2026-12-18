//! Video encoding: NV12 frames in, H.264 or HEVC access units out, ready
//! for MP4 (length-prefixed NAL units, parameter sets kept aside).
//!
//! The encoder is the phone's hardware one when it has a stateful V4L2
//! memory-to-memory encoder: braun finds it by what it can do (a
//! multi-planar M2M node that takes NV12 and gives H.264 or HEVC), never by
//! its driver's name, and drives it as the kernel's "Memory-to-memory
//! Stateful Video Encoder Interface" describes. A software encoder can join
//! `Encoder` as another variant for phones without one.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use crate::v4l2::{
    self, Buffer, EncoderCmd, ExportBuffer, Format, PixFormatMplane, Plane, RequestBuffers,
    Selection, StreamParm, cid, ioctl,
};

const fn fourcc(code: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*code)
}

const NV12: u32 = fourcc(b"NV12");
const NV12M: u32 = fourcc(b"NM12");
const H264: u32 = fourcc(b"H264");
const HEVC: u32 = fourcc(b"HEVC");

/// Frames the encoder takes in at once; the driver may ask for more.
const INPUTS: u32 = 6;
/// Encoded buffers queued for the encoder to fill.
const OUTPUTS: u32 = 8;
/// How long the drain at the end may take.
const DRAIN_MS: i32 = 2000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
}

impl Codec {
    pub fn name(self) -> &'static str {
        match self {
            Codec::H264 => "h264",
            Codec::Hevc => "hevc",
        }
    }

    fn fourcc(self) -> u32 {
        match self {
            Codec::H264 => H264,
            Codec::Hevc => HEVC,
        }
    }
}

/// What to encode.
#[derive(Clone, Copy, Debug)]
pub struct Settings {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Bits per second.
    pub bitrate: u32,
}

impl Settings {
    /// About what phones record at: 17 Mbit/s for H.264 1080p30, less for
    /// HEVC.
    pub fn default_bitrate(codec: Codec, width: u32, height: u32, fps: u32) -> u32 {
        let h264 = width as u64 * height as u64 * fps as u64 * 27 / 100;
        let bits = match codec {
            Codec::H264 => h264,
            Codec::Hevc => h264 * 6 / 10,
        };
        bits.clamp(1_000_000, 200_000_000) as u32
    }
}

/// How an input frame lies in memory: NV12, the Y plane `stride` bytes a
/// row and `height` rows (which may be more than the picture's), then the
/// interleaved UV plane, in the same buffer or a second one.
#[derive(Clone, Copy, Debug)]
pub struct Layout {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    /// Where the UV plane starts, in the first buffer; 0 when it has a
    /// buffer of its own.
    pub uv_offset: usize,
    /// Bytes of the whole frame (both planes).
    pub bytes: usize,
}

/// One encoded frame: length-prefixed (4 bytes, big-endian) NAL units,
/// without the parameter sets.
pub struct Packet {
    pub data: Vec<u8>,
    /// The input frame's time, in microseconds.
    pub pts_us: i64,
    pub key: bool,
}

/// An input frame to fill.
pub struct Planes<'a> {
    pub y: &'a mut [u8],
    pub uv: &'a mut [u8],
}

/// A stateful V4L2 encoder found on this device.
#[derive(Clone, Debug)]
pub struct Found {
    pub path: PathBuf,
    pub driver: String,
    pub card: String,
    pub codecs: Vec<Codec>,
    /// It takes NV12 in one buffer; otherwise NV12M, two.
    pub contiguous: bool,
}

/// Every stateful V4L2 encoder there is, by its capabilities.
pub fn find() -> Vec<Found> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir("/dev")
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("video"))
                })
                .collect()
        })
        .unwrap_or_default();
    paths.sort_by_key(|path| {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        name.trim_start_matches("video")
            .parse::<u32>()
            .unwrap_or(u32::MAX)
    });
    paths.iter().filter_map(|path| probe(path)).collect()
}

fn probe(path: &Path) -> Option<Found> {
    let file = open_node(path).ok()?;
    let capability = v4l2::capability(&file).ok()?;
    let caps = if capability.capabilities & v4l2::CAP_DEVICE_CAPS != 0 {
        capability.device_caps
    } else {
        capability.capabilities
    };
    if caps & v4l2::CAP_VIDEO_M2M_MPLANE == 0 || caps & v4l2::CAP_STREAMING == 0 {
        return None;
    }
    let coded = v4l2::formats(&file, v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE);
    let codecs: Vec<Codec> = [Codec::H264, Codec::Hevc]
        .into_iter()
        .filter(|codec| {
            coded.iter().any(|&(format, flags)| {
                format == codec.fourcc() && flags & v4l2::FMT_FLAG_COMPRESSED != 0
            })
        })
        .collect();
    let raw = v4l2::formats(&file, v4l2::BUF_TYPE_VIDEO_OUTPUT_MPLANE);
    let has = |wanted: u32| raw.iter().any(|&(format, _)| format == wanted);
    if codecs.is_empty() || !(has(NV12) || has(NV12M)) {
        return None;
    }
    Some(Found {
        path: path.to_path_buf(),
        driver: v4l2::text(&capability.driver),
        card: v4l2::text(&capability.card),
        codecs,
        contiguous: has(NV12),
    })
}

fn open_node(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", path.display())))
}

/// An encoder: the hardware's, or (later) software.
pub enum Encoder {
    V4l2(V4l2Encoder),
}

impl Encoder {
    /// The first encoder that takes `settings`.
    pub fn open(settings: &Settings) -> io::Result<Self> {
        let mut failures = Vec::new();
        for found in find() {
            if !found.codecs.contains(&settings.codec) {
                continue;
            }
            match V4l2Encoder::open(&found, settings) {
                Ok(encoder) => return Ok(Encoder::V4l2(encoder)),
                Err(error) => failures.push(format!("{}: {error}", found.path.display())),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            if failures.is_empty() {
                format!("no {} encoder", settings.codec.name())
            } else {
                failures.join("; ")
            },
        ))
    }

    /// What it is, for messages.
    pub fn name(&self) -> String {
        match self {
            Encoder::V4l2(encoder) => encoder.name.clone(),
        }
    }

    /// What it notes about the settings it could not take.
    pub fn notes(&self) -> &[String] {
        match self {
            Encoder::V4l2(encoder) => &encoder.notes,
        }
    }

    pub fn layout(&self) -> Layout {
        match self {
            Encoder::V4l2(encoder) => encoder.layout,
        }
    }

    /// A free input frame, if any: its index.
    pub fn input(&mut self) -> io::Result<Option<usize>> {
        match self {
            Encoder::V4l2(encoder) => encoder.input(),
        }
    }

    /// The memory of input frame `index`.
    pub fn planes(&mut self, index: usize) -> Planes<'_> {
        match self {
            Encoder::V4l2(encoder) => encoder.planes(index),
        }
    }

    /// The DMA-BUFs of each input frame (one per plane) and their sizes,
    /// for a GPU to write; none where the driver gives none.
    pub fn dmabufs(&self) -> Vec<Option<(RawFd, usize)>> {
        match self {
            Encoder::V4l2(encoder) => encoder.dmabufs(),
        }
    }

    /// Hands input frame `index`, filled, to the encoder.
    pub fn submit(&mut self, index: usize, pts_us: i64) -> io::Result<()> {
        match self {
            Encoder::V4l2(encoder) => encoder.submit(index, pts_us),
        }
    }

    /// Encoded frames ready, waiting at most `wait_ms` for the first.
    pub fn packets(&mut self, wait_ms: i32) -> io::Result<Vec<Packet>> {
        match self {
            Encoder::V4l2(encoder) => encoder.packets(wait_ms),
        }
    }

    /// Encodes what is still queued and stops; the last packets.
    pub fn finish(&mut self) -> io::Result<Vec<Packet>> {
        match self {
            Encoder::V4l2(encoder) => encoder.finish(),
        }
    }

    /// The parameter sets seen so far: VPS (HEVC), SPS, PPS.
    pub fn headers(&self) -> &[Vec<u8>] {
        match self {
            Encoder::V4l2(encoder) => &encoder.parser.headers,
        }
    }

    /// Asks for the next frame to be a key frame.
    pub fn key_frame(&self) {
        match self {
            Encoder::V4l2(encoder) => {
                let _ = v4l2::set(&encoder.file, cid::FORCE_KEY_FRAME, 0);
            }
        }
    }

    pub fn codec(&self) -> Codec {
        match self {
            Encoder::V4l2(encoder) => encoder.parser.codec,
        }
    }
}

/// One mmap'd plane of a buffer, with its DMA-BUF when the driver exports.
struct Mapping {
    data: *mut u8,
    length: usize,
    dmabuf: Option<OwnedFd>,
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: mapped with this length by `map`.
        unsafe { libc::munmap(self.data.cast(), self.length) };
    }
}

pub struct V4l2Encoder {
    name: String,
    file: File,
    layout: Layout,
    /// Planes per input buffer: 1 for NV12, 2 for NV12M.
    input_planes: usize,
    inputs: Vec<Vec<Mapping>>,
    /// The planes a queued or taken back input buffer is described in.
    input_desc: [Plane; 2],
    free: Vec<usize>,
    outputs: Vec<Mapping>,
    parser: Parser,
    notes: Vec<String>,
    streaming: bool,
}

// The mappings are only touched from the thread that owns the encoder.
unsafe impl Send for V4l2Encoder {}

fn format(kind: u32, width: u32, height: u32, pixelformat: u32, planes: u8) -> Format {
    Format {
        kind,
        _pad: 0,
        pix: PixFormatMplane {
            width,
            height,
            pixelformat,
            field: v4l2::FIELD_NONE,
            num_planes: planes,
            ..Default::default()
        },
        _rest: [0; 200 - size_of::<PixFormatMplane>()],
        _align: [],
    }
}

fn buffer(kind: u32, index: u32, planes: &mut [Plane]) -> Buffer {
    Buffer {
        index,
        kind,
        bytesused: 0,
        flags: 0,
        field: 0,
        timestamp: libc::timeval {
            tv_sec: 0,
            tv_usec: 0,
        },
        timecode: [0; 4],
        sequence: 0,
        memory: v4l2::MEMORY_MMAP,
        planes: planes.as_mut_ptr(),
        length: planes.len() as u32,
        reserved2: 0,
        request_fd: 0,
    }
}

/// The least level, from 4.1 up, whose frame size and sample rate a
/// stream of `settings` keeps within, as the control's menu index; the
/// highest when none does.
fn level(settings: &Settings) -> u32 {
    let (width, height) = (settings.width as u64, settings.height as u64);
    let fps = settings.fps as u64;
    match settings.codec {
        // H.264 (Table A-1): macroblocks a frame, macroblocks a second.
        Codec::H264 => {
            let frame = width.div_ceil(16) * height.div_ceil(16);
            let levels = [
                (12, 8_192, 245_760),      // 4.1
                (13, 8_704, 522_240),      // 4.2
                (14, 22_080, 589_824),     // 5
                (15, 36_864, 983_040),     // 5.1
                (16, 36_864, 2_073_600),   // 5.2
                (17, 139_264, 4_177_920),  // 6
                (18, 139_264, 8_355_840),  // 6.1
                (19, 139_264, 16_711_680), // 6.2
            ];
            levels
                .iter()
                .find(|&&(_, size, rate)| frame <= size && frame * fps <= rate)
                .map_or(19, |&(index, ..)| index)
        }
        // HEVC (Table A.8): luma samples a frame, luma samples a second.
        Codec::Hevc => {
            let frame = width * height;
            let levels = [
                (6, 2_228_224, 133_693_440),     // 4.1
                (7, 8_912_896, 267_386_880),     // 5
                (8, 8_912_896, 534_773_760),     // 5.1
                (9, 8_912_896, 1_069_547_520),   // 5.2
                (10, 35_651_584, 1_069_547_520), // 6
                (11, 35_651_584, 2_139_095_040), // 6.1
                (12, 35_651_584, 4_278_190_080), // 6.2
            ];
            levels
                .iter()
                .find(|&&(_, size, rate)| frame <= size && frame * fps <= rate)
                .map_or(12, |&(index, ..)| index)
        }
    }
}

impl V4l2Encoder {
    pub fn open(found: &Found, settings: &Settings) -> io::Result<Self> {
        let file = open_node(&found.path)?;
        let mut notes = Vec::new();

        // The coded side first: it decides what the raw side may be.
        let mut coded = format(
            v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE,
            settings.width,
            settings.height,
            settings.codec.fourcc(),
            1,
        );
        coded.pix.planes[0].sizeimage = (settings.width * settings.height * 3 / 4).max(1 << 20);
        ioctl(&file, v4l2::VIDIOC_S_FMT, &mut coded)?;
        let raw_format = if found.contiguous { NV12 } else { NV12M };
        let input_planes = if found.contiguous { 1 } else { 2 };
        let mut raw = format(
            v4l2::BUF_TYPE_VIDEO_OUTPUT_MPLANE,
            settings.width,
            settings.height,
            raw_format,
            input_planes as u8,
        );
        ioctl(&file, v4l2::VIDIOC_S_FMT, &mut raw)?;
        let mut raw = format(v4l2::BUF_TYPE_VIDEO_OUTPUT_MPLANE, 0, 0, 0, 0);
        ioctl(&file, v4l2::VIDIOC_G_FMT, &mut raw)?;
        let pix = raw.pix;
        let (raw_width, raw_height, raw_pixelformat) = (pix.width, pix.height, pix.pixelformat);
        if raw_pixelformat != raw_format
            || raw_width < settings.width
            || raw_height < settings.height
        {
            return Err(io::Error::other(format!(
                "took {raw_width}x{raw_height} {:08x} for {}x{} NV12",
                raw_pixelformat, settings.width, settings.height
            )));
        }
        let planes = pix.planes;
        let stride = planes[0].bytesperline as usize;
        let (uv_offset, bytes) = if input_planes == 1 {
            let size = planes[0].sizeimage as usize;
            (stride * raw_height as usize, size)
        } else {
            (
                0,
                planes[0].sizeimage as usize + planes[1].sizeimage as usize,
            )
        };
        if stride < settings.width as usize
            || (input_planes == 1 && bytes < uv_offset + stride * raw_height as usize / 2)
        {
            return Err(io::Error::other("an NV12 layout braun does not follow"));
        }
        // The picture is the top left of the padded frame.
        let mut crop = Selection {
            kind: v4l2::BUF_TYPE_VIDEO_OUTPUT_MPLANE,
            target: v4l2::SEL_TGT_CROP,
            rect: v4l2::Rect {
                left: 0,
                top: 0,
                width: settings.width,
                height: settings.height,
            },
            ..Default::default()
        };
        if ioctl(&file, v4l2::VIDIOC_S_SELECTION, &mut crop).is_err() {
            notes.push("no crop selection".into());
        }
        for kind in [
            v4l2::BUF_TYPE_VIDEO_OUTPUT_MPLANE,
            v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE,
        ] {
            // SAFETY: all-zero is a valid StreamParm.
            let mut parm: StreamParm = unsafe { std::mem::zeroed() };
            parm.kind = kind;
            parm.timeperframe = v4l2::Fract {
                numerator: 1,
                denominator: settings.fps,
            };
            if let Err(error) = ioctl(&file, v4l2::VIDIOC_S_PARM, &mut parm) {
                notes.push(format!("frame rate on buffer type {kind}: {error}"));
            }
        }

        let (profile, level_id) = match settings.codec {
            // High, Main.
            Codec::H264 => ((cid::H264_PROFILE, 4), cid::H264_LEVEL),
            Codec::Hevc => ((cid::HEVC_PROFILE, 0), cid::HEVC_LEVEL),
        };
        let controls = [
            (cid::B_FRAMES, 0, false),
            (cid::BITRATE_MODE, 0, false),
            (cid::BITRATE, settings.bitrate as i64, true),
            (cid::BITRATE_PEAK, settings.bitrate as i64 * 3 / 2, false),
            (cid::GOP_SIZE, settings.fps as i64, false),
            (cid::PREPEND_SPSPPS_TO_IDR, 1, false),
            (profile.0, profile.1, false),
            (level_id, level(settings) as i64, false),
        ];
        for (id, value, needed) in controls {
            let Ok(range) = v4l2::range(&file, id) else {
                if needed {
                    return Err(io::Error::other(format!("no control {id:08x}")));
                }
                continue;
            };
            let value = value.clamp(range.min, range.max);
            if let Err(error) = v4l2::set(&file, id, value as i32) {
                if needed {
                    return Err(error);
                }
                notes.push(format!("control {id:08x} = {value}: {error}"));
            }
        }

        let wanted = v4l2::value(&file, cid::MIN_BUFFERS_FOR_OUTPUT)
            .map_or(INPUTS, |min| (min as u32).max(INPUTS));
        let mut encoder = Self {
            name: format!("{} ({})", found.card, found.path.display()),
            file,
            layout: Layout {
                width: settings.width,
                height: raw_height,
                stride,
                uv_offset,
                bytes,
            },
            input_planes,
            inputs: Vec::new(),
            input_desc: [Plane::default(); 2],
            free: Vec::new(),
            outputs: Vec::new(),
            parser: Parser::new(settings.codec),
            notes,
            streaming: false,
        };
        let count = encoder.request(v4l2::BUF_TYPE_VIDEO_OUTPUT_MPLANE, wanted)?;
        for index in 0..count {
            let planes = encoder.map(v4l2::BUF_TYPE_VIDEO_OUTPUT_MPLANE, index, input_planes)?;
            encoder.inputs.push(planes);
            encoder.free.push(index as usize);
        }
        let count = encoder.request(v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE, OUTPUTS)?;
        for index in 0..count {
            let mut planes = encoder.map(v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE, index, 1)?;
            encoder.outputs.push(planes.remove(0));
            encoder.queue_output(index)?;
        }
        for kind in [
            v4l2::BUF_TYPE_VIDEO_OUTPUT_MPLANE,
            v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE,
        ] {
            let mut kind = kind as i32;
            ioctl(&encoder.file, v4l2::VIDIOC_STREAMON, &mut kind)?;
        }
        encoder.streaming = true;
        Ok(encoder)
    }

    fn request(&self, kind: u32, count: u32) -> io::Result<u32> {
        let mut request = RequestBuffers {
            count,
            kind,
            memory: v4l2::MEMORY_MMAP,
            ..Default::default()
        };
        ioctl(&self.file, v4l2::VIDIOC_REQBUFS, &mut request)?;
        if request.count == 0 {
            return Err(io::Error::other("the encoder gave no buffers"));
        }
        Ok(request.count)
    }

    /// Maps buffer `index` of `kind`, every plane, and exports each.
    fn map(&self, kind: u32, index: u32, count: usize) -> io::Result<Vec<Mapping>> {
        let mut planes = vec![Plane::default(); count];
        let mut query = buffer(kind, index, &mut planes);
        ioctl(&self.file, v4l2::VIDIOC_QUERYBUF, &mut query)?;
        let mut mappings = Vec::with_capacity(count);
        for (number, plane) in planes.iter().enumerate() {
            let length = plane.length as usize;
            // SAFETY: maps the driver's buffer at the offset it gave.
            let data = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    length,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    self.file.as_raw_fd(),
                    plane.mem_offset as libc::off_t,
                )
            };
            if data == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            let mut export = ExportBuffer {
                kind,
                index,
                plane: number as u32,
                flags: (libc::O_RDWR | libc::O_CLOEXEC) as u32,
                ..Default::default()
            };
            let dmabuf = (kind == v4l2::BUF_TYPE_VIDEO_OUTPUT_MPLANE
                && ioctl(&self.file, v4l2::VIDIOC_EXPBUF, &mut export).is_ok()
                && export.fd >= 0)
                // SAFETY: the kernel just made this fd for us.
                .then(|| unsafe { OwnedFd::from_raw_fd(export.fd) });
            mappings.push(Mapping {
                data: data.cast(),
                length,
                dmabuf,
            });
        }
        Ok(mappings)
    }

    fn queue_output(&self, index: u32) -> io::Result<()> {
        let mut planes = [Plane::default(); 1];
        let mut queued = buffer(v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE, index, &mut planes);
        ioctl(&self.file, v4l2::VIDIOC_QBUF, &mut queued)
    }

    /// Takes back the input frames the encoder is done with.
    fn reclaim(&mut self) -> io::Result<()> {
        loop {
            let planes = &mut self.input_desc[..self.input_planes];
            planes.fill(Plane::default());
            let mut done = buffer(v4l2::BUF_TYPE_VIDEO_OUTPUT_MPLANE, 0, planes);
            match ioctl(&self.file, v4l2::VIDIOC_DQBUF, &mut done) {
                Ok(()) => self.free.push(done.index as usize),
                Err(error)
                    if error.kind() == io::ErrorKind::WouldBlock
                        || error.raw_os_error() == Some(libc::EPIPE) =>
                {
                    return Ok(());
                }
                Err(error) => return Err(error),
            }
        }
    }

    fn input(&mut self) -> io::Result<Option<usize>> {
        if self.free.is_empty() {
            self.reclaim()?;
        }
        Ok(self.free.pop())
    }

    fn planes(&mut self, index: usize) -> Planes<'_> {
        let layout = self.layout;
        let chroma = layout.stride * layout.height as usize / 2;
        let buffers = &self.inputs[index];
        // SAFETY: the buffer is mapped writable and is not queued: braun
        // holds it between `input` and `submit`.
        unsafe {
            if self.input_planes == 1 {
                let all = std::slice::from_raw_parts_mut(buffers[0].data, buffers[0].length);
                let (y, uv) = all.split_at_mut(layout.uv_offset);
                let chroma = chroma.min(uv.len());
                Planes {
                    y,
                    uv: &mut uv[..chroma],
                }
            } else {
                Planes {
                    y: std::slice::from_raw_parts_mut(buffers[0].data, buffers[0].length),
                    uv: std::slice::from_raw_parts_mut(buffers[1].data, buffers[1].length),
                }
            }
        }
    }

    fn dmabufs(&self) -> Vec<Option<(RawFd, usize)>> {
        self.inputs
            .iter()
            .map(|planes| {
                // The GPU writes whole frames: only one-buffer NV12.
                match planes.as_slice() {
                    [plane] => plane
                        .dmabuf
                        .as_ref()
                        .map(|fd| (fd.as_raw_fd(), plane.length)),
                    _ => None,
                }
            })
            .collect()
    }

    fn submit(&mut self, index: usize, pts_us: i64) -> io::Result<()> {
        let layout = self.layout;
        let planes = &mut self.input_desc[..self.input_planes];
        planes.fill(Plane::default());
        if self.input_planes == 1 {
            planes[0].bytesused = layout.bytes as u32;
            planes[0].length = self.inputs[index][0].length as u32;
        } else {
            for (plane, mapping) in planes.iter_mut().zip(&self.inputs[index]) {
                plane.bytesused = mapping.length as u32;
                plane.length = mapping.length as u32;
            }
        }
        let mut queued = buffer(v4l2::BUF_TYPE_VIDEO_OUTPUT_MPLANE, index as u32, planes);
        queued.timestamp = libc::timeval {
            tv_sec: (pts_us.div_euclid(1_000_000)) as libc::time_t,
            tv_usec: (pts_us.rem_euclid(1_000_000)) as libc::suseconds_t,
        };
        if let Err(error) = ioctl(&self.file, v4l2::VIDIOC_QBUF, &mut queued) {
            self.free.push(index);
            return Err(error);
        }
        Ok(())
    }

    fn wait(&self, wait_ms: i32) -> io::Result<bool> {
        let mut poll = libc::pollfd {
            fd: self.file.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one pollfd for the encoder.
        let ready = unsafe { libc::poll(&mut poll, 1, wait_ms) };
        if ready < 0 {
            let error = io::Error::last_os_error();
            return if error.kind() == io::ErrorKind::Interrupted {
                Ok(false)
            } else {
                Err(error)
            };
        }
        Ok(ready > 0 && poll.revents & (libc::POLLIN | libc::POLLERR) != 0)
    }

    /// The next encoded buffer, if one is done: its packet (none for an
    /// empty or broken one) and whether it was the last.
    fn dequeue(&mut self) -> io::Result<Option<(Option<Packet>, bool)>> {
        let mut planes = [Plane::default(); 1];
        let mut done = buffer(v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE, 0, &mut planes);
        match ioctl(&self.file, v4l2::VIDIOC_DQBUF, &mut done) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            // Past the last buffer.
            Err(error) if error.raw_os_error() == Some(libc::EPIPE) => {
                return Ok(Some((None, true)));
            }
            Err(error) => return Err(error),
        }
        let index = done.index;
        let last = done.flags & v4l2::BUF_FLAG_LAST != 0;
        let mapping = &self.outputs[index as usize];
        let used = (planes[0].bytesused as usize).min(mapping.length);
        let offset = (planes[0].data_offset as usize).min(used);
        let packet = (used > offset && done.flags & v4l2::BUF_FLAG_ERROR == 0)
            .then(|| {
                // SAFETY: the driver filled `used` bytes of this mapping and
                // gave the buffer back.
                let bytes =
                    unsafe { std::slice::from_raw_parts(mapping.data.add(offset), used - offset) };
                let pts_us = v4l2::micros(done.timestamp);
                self.parser
                    .packet(bytes, pts_us, done.flags & v4l2::BUF_FLAG_KEYFRAME != 0)
            })
            .flatten();
        if !last {
            self.queue_output(index)?;
        }
        Ok(Some((packet, last)))
    }

    fn packets(&mut self, wait_ms: i32) -> io::Result<Vec<Packet>> {
        let mut packets = Vec::new();
        if self.wait(wait_ms)? {
            while let Some((packet, last)) = self.dequeue()? {
                packets.extend(packet);
                if last {
                    break;
                }
            }
        }
        self.reclaim()?;
        Ok(packets)
    }

    fn finish(&mut self) -> io::Result<Vec<Packet>> {
        let mut packets = Vec::new();
        if !self.streaming {
            return Ok(packets);
        }
        let mut stop = EncoderCmd {
            cmd: v4l2::ENC_CMD_STOP,
            ..Default::default()
        };
        ioctl(&self.file, v4l2::VIDIOC_ENCODER_CMD, &mut stop)?;
        let deadline =
            std::time::Instant::now() + std::time::Duration::from_millis(DRAIN_MS as u64);
        'drain: while std::time::Instant::now() < deadline {
            if !self.wait(100)? {
                continue;
            }
            while let Some((packet, last)) = self.dequeue()? {
                packets.extend(packet);
                if last {
                    break 'drain;
                }
            }
        }
        self.stop();
        Ok(packets)
    }

    fn stop(&mut self) {
        if !self.streaming {
            return;
        }
        self.streaming = false;
        for kind in [
            v4l2::BUF_TYPE_VIDEO_OUTPUT_MPLANE,
            v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE,
        ] {
            let mut kind = kind as i32;
            let _ = ioctl(&self.file, v4l2::VIDIOC_STREAMOFF, &mut kind);
        }
    }
}

impl Drop for V4l2Encoder {
    fn drop(&mut self) {
        self.stop();
        self.inputs.clear();
        self.outputs.clear();
        for kind in [
            v4l2::BUF_TYPE_VIDEO_OUTPUT_MPLANE,
            v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE,
        ] {
            let mut request = RequestBuffers {
                count: 0,
                kind,
                memory: v4l2::MEMORY_MMAP,
                ..Default::default()
            };
            let _ = ioctl(&self.file, v4l2::VIDIOC_REQBUFS, &mut request);
        }
    }
}

/// The NAL units of an Annex B byte stream, without their start codes and
/// the zero bytes that pad them.
pub fn nal_units(stream: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut at = 0;
    while at + 3 <= stream.len() {
        if stream[at] == 0 && stream[at + 1] == 0 && stream[at + 2] == 1 {
            starts.push(at + 3);
            at += 3;
        } else {
            at += 1;
        }
    }
    let mut units = Vec::with_capacity(starts.len());
    for (number, &start) in starts.iter().enumerate() {
        let end = starts
            .get(number + 1)
            .map_or(stream.len(), |&next| next - 3);
        let mut unit = &stream[start..end];
        while let [rest @ .., 0] = unit {
            unit = rest;
        }
        if !unit.is_empty() {
            units.push(unit);
        }
    }
    units
}

/// What a NAL unit is, as far as MP4 cares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    /// A parameter set: VPS 0, SPS 1, PPS 2.
    Header(usize),
    Delimiter,
    Key,
    Other,
}

pub fn unit(codec: Codec, nal: &[u8]) -> Unit {
    let Some(&first) = nal.first() else {
        return Unit::Other;
    };
    match codec {
        Codec::H264 => match first & 0x1f {
            7 => Unit::Header(1),
            8 => Unit::Header(2),
            9 => Unit::Delimiter,
            5 => Unit::Key,
            _ => Unit::Other,
        },
        Codec::Hevc => match (first >> 1) & 0x3f {
            32 => Unit::Header(0),
            33 => Unit::Header(1),
            34 => Unit::Header(2),
            35 => Unit::Delimiter,
            16..=21 => Unit::Key,
            _ => Unit::Other,
        },
    }
}

/// Turns the encoder's Annex B buffers into MP4 samples and keeps the
/// parameter sets.
pub struct Parser {
    pub codec: Codec,
    /// VPS (HEVC only), SPS, PPS: the first of each seen.
    pub headers: Vec<Vec<u8>>,
    found: [Option<Vec<u8>>; 3],
}

impl Parser {
    pub fn new(codec: Codec) -> Self {
        Self {
            codec,
            headers: Vec::new(),
            found: [None, None, None],
        }
    }

    /// The sample in `stream`; none when it held only parameter sets.
    pub fn packet(&mut self, stream: &[u8], pts_us: i64, key: bool) -> Option<Packet> {
        let mut data = Vec::with_capacity(stream.len());
        let mut key = key;
        for nal in nal_units(stream) {
            match unit(self.codec, nal) {
                Unit::Header(slot) => {
                    if self.found[slot].is_none() {
                        self.found[slot] = Some(nal.to_vec());
                        let first = if self.codec == Codec::Hevc { 0 } else { 1 };
                        if self.found[first..].iter().all(Option::is_some) {
                            self.headers = self.found[first..].iter().flatten().cloned().collect();
                        }
                    }
                }
                Unit::Delimiter => {}
                kind => {
                    key |= kind == Unit::Key;
                    data.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                    data.extend_from_slice(nal);
                }
            }
        }
        (!data.is_empty()).then_some(Packet { data, pts_us, key })
    }
}

/// `packet` back as an Annex B access unit, the parameter sets first on a
/// key frame: for writing a raw stream.
pub fn annexb(packet: &Packet, headers: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::with_capacity(packet.data.len() + 64);
    if packet.key {
        for header in headers {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(header);
        }
    }
    let mut rest = packet.data.as_slice();
    while let Some((length, tail)) = rest.split_first_chunk::<4>() {
        let length = (u32::from_be_bytes(*length) as usize).min(tail.len());
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&tail[..length]);
        rest = &tail[length..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{Codec, Parser, Settings, annexb, level, nal_units};

    #[test]
    fn levels() {
        let at = |codec, width, height, fps| {
            level(&Settings {
                codec,
                width,
                height,
                fps,
                bitrate: 0,
            })
        };
        // H.264 menu: 4.1 = 12, 4.2 = 13, 5.1 = 15, 5.2 = 16.
        assert_eq!(at(Codec::H264, 1920, 1080, 30), 12);
        assert_eq!(at(Codec::H264, 1920, 1080, 60), 13);
        assert_eq!(at(Codec::H264, 1920, 1080, 120), 15);
        assert_eq!(at(Codec::H264, 3840, 2160, 30), 15);
        assert_eq!(at(Codec::H264, 3840, 2160, 60), 16);
        // HEVC menu: 4.1 = 6, 5 = 7, 5.1 = 8, 5.2 = 9.
        assert_eq!(at(Codec::Hevc, 1920, 1080, 60), 6);
        assert_eq!(at(Codec::Hevc, 1920, 1080, 120), 7);
        assert_eq!(at(Codec::Hevc, 3840, 2160, 30), 7);
        assert_eq!(at(Codec::Hevc, 3840, 2160, 60), 8);
        assert_eq!(at(Codec::Hevc, 3840, 2160, 120), 9);
    }

    #[test]
    fn annexb_round_trip() {
        let stream = [
            0, 0, 0, 1, 0x67, 0x64, 0, 0x28, 0, 0, 1, 0x68, 0xee, 0, 0, 0, 1, 0x65, 0x88, 0x80, 0,
            0,
        ];
        let units = nal_units(&stream);
        assert_eq!(units.len(), 3);
        assert_eq!(units[0], &[0x67, 0x64, 0, 0x28]);
        assert_eq!(units[2], &[0x65, 0x88, 0x80]);
        let mut parser = Parser::new(Codec::H264);
        let packet = parser.packet(&stream, 33_333, false).unwrap();
        assert!(packet.key);
        assert_eq!(packet.data, [0, 0, 0, 3, 0x65, 0x88, 0x80]);
        assert_eq!(
            parser.headers,
            [vec![0x67, 0x64, 0, 0x28], vec![0x68, 0xee]]
        );
        let back = annexb(&packet, &parser.headers);
        assert_eq!(nal_units(&back), units);
    }

    #[test]
    fn hevc_headers() {
        let stream = [
            0, 0, 0, 1, 0x40, 1, 0xaa, 0, 0, 0, 1, 0x42, 1, 0xbb, 0, 0, 0, 1, 0x44, 1, 0xcc, 0, 0,
            0, 1, 0x26, 1, 0xdd,
        ];
        let mut parser = Parser::new(Codec::Hevc);
        let packet = parser.packet(&stream, 0, false).unwrap();
        assert!(packet.key);
        assert_eq!(parser.headers.len(), 3);
        assert_eq!(parser.headers[0], [0x40, 1, 0xaa]);
    }
}
