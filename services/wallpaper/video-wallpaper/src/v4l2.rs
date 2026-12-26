//! A stateful V4L2 memory-to-memory decoder (the kernel's "dev-decoder"
//! interface), such as Qualcomm Iris: compressed access units go in on the
//! OUTPUT queue, NV12 frames come out on the CAPTURE queue. Each CAPTURE
//! buffer is exported once as a DMA-BUF, so a frame reaches the compositor
//! as the decoder wrote it.

use std::ffi::CString;
use std::fs;
use std::io;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};

use crate::decoder::{Decoder, FramePlane, Picture};
use crate::mp4::{CONSTRAINED_BASELINE, Codec, Color, Matrix, Track};
use crate::nv12::Nv12;
use crate::refusal::Refusal;

const TYPE_CAPTURE: u32 = 1;
const TYPE_CAPTURE_MPLANE: u32 = 9;
const TYPE_OUTPUT_MPLANE: u32 = 10;
const MEMORY_MMAP: u32 = 1;
const CAP_VIDEO_M2M_MPLANE: u32 = 0x4000;
const CAP_DEVICE_CAPS: u32 = 0x8000_0000;
const EVENT_EOS: u32 = 2;
const EVENT_SOURCE_CHANGE: u32 = 5;
const BUF_FLAG_ERROR: u32 = 0x40;
const BUF_FLAG_LAST: u32 = 0x10_0000;
const BUF_FLAG_TIMESTAMP_MASK: u32 = 0xe000;
const BUF_FLAG_TIMESTAMP_COPY: u32 = 0x4000;
const SEL_TGT_COMPOSE: u32 = 0x100;
const CID_MIN_BUFFERS_FOR_CAPTURE: u32 = 0x0098_0927;
const CID_H264_PROFILE: u32 = 0x0099_0a6b;
const CID_HEVC_PROFILE: u32 = 0x0099_0b67;
const FRMSIZE_DISCRETE: u32 = 1;
const DMA_BUF_SYNC_READ: u64 = 1;
const DMA_BUF_SYNC_END: u64 = 4;

const PIX_FMT_H264: u32 = u32::from_le_bytes(*b"H264");
const PIX_FMT_HEVC: u32 = u32::from_le_bytes(*b"HEVC");
const PIX_FMT_NV12: u32 = u32::from_le_bytes(*b"NV12");

const OUTPUT_BUFFERS: u32 = 4;

#[repr(C)]
struct Capability {
    driver: [u8; 16],
    card: [u8; 32],
    bus_info: [u8; 32],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

#[repr(C)]
struct FmtDesc {
    index: u32,
    kind: u32,
    flags: u32,
    description: [u8; 32],
    pixelformat: u32,
    mbus_code: u32,
    reserved: [u32; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PlanePixFormat {
    sizeimage: u32,
    bytesperline: u32,
    reserved: [u16; 6],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PixFormatMplane {
    width: u32,
    height: u32,
    pixelformat: u32,
    field: u32,
    colorspace: u32,
    plane_fmt: [PlanePixFormat; 8],
    num_planes: u8,
    flags: u8,
    ycbcr_enc: u8,
    quantization: u8,
    xfer_func: u8,
    reserved: [u8; 7],
}

#[repr(C)]
union FormatUnion {
    pix_mp: PixFormatMplane,
    raw: [u64; 25],
}

#[repr(C)]
struct Format {
    kind: u32,
    fmt: FormatUnion,
}

#[repr(C)]
struct RequestBuffers {
    count: u32,
    kind: u32,
    memory: u32,
    capabilities: u32,
    flags: u8,
    reserved: [u8; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Plane {
    bytesused: u32,
    length: u32,
    /// mem_offset for MMAP.
    m: u64,
    data_offset: u32,
    reserved: [u32; 11],
}

#[repr(C)]
struct Buffer {
    index: u32,
    kind: u32,
    bytesused: u32,
    flags: u32,
    field: u32,
    timestamp: [i64; 2],
    timecode: [u32; 4],
    sequence: u32,
    memory: u32,
    /// The planes array for multi-planar buffers.
    planes: *mut Plane,
    length: u32,
    reserved2: u32,
    request_fd: i32,
}

#[repr(C)]
struct ExportBuffer {
    kind: u32,
    index: u32,
    plane: u32,
    flags: u32,
    fd: i32,
    reserved: [u32; 11],
}

#[repr(C)]
struct EventSubscription {
    kind: u32,
    id: u32,
    flags: u32,
    reserved: [u32; 5],
}

#[repr(C)]
struct Event {
    kind: u32,
    u: [u64; 8],
    pending: u32,
    sequence: u32,
    timestamp: [i64; 2],
    id: u32,
    reserved: [u32; 8],
}

#[repr(C)]
struct Selection {
    kind: u32,
    target: u32,
    flags: u32,
    r: [i32; 4],
    reserved: [u32; 9],
}

#[repr(C)]
struct Control {
    id: u32,
    value: i32,
}

#[repr(C)]
struct QueryControl {
    id: u32,
    kind: u32,
    name: [u8; 32],
    minimum: i32,
    maximum: i32,
    step: i32,
    default: i32,
    flags: u32,
    reserved: [u32; 2],
}

#[repr(C)]
struct QueryMenu {
    id: u32,
    index: u32,
    /// Its name, in a union with a 64-bit number, in a packed structure.
    name: [u8; 32],
    reserved: u32,
}

#[repr(C)]
struct FrameSize {
    index: u32,
    pixel_format: u32,
    kind: u32,
    /// Width and height, or the least, greatest and step of each.
    size: [u32; 6],
    reserved: [u32; 2],
}

const fn ioc(dir: u64, nr: u64, size: usize) -> u64 {
    (dir << 30) | ((size as u64) << 16) | ((b'V' as u64) << 8) | nr
}
const R: u64 = 2;
const W: u64 = 1;
const RW: u64 = 3;
const QUERYCAP: u64 = ioc(R, 0, size_of::<Capability>());
const ENUM_FMT: u64 = ioc(RW, 2, size_of::<FmtDesc>());
const G_FMT: u64 = ioc(RW, 4, size_of::<Format>());
const S_FMT: u64 = ioc(RW, 5, size_of::<Format>());
const REQBUFS: u64 = ioc(RW, 8, size_of::<RequestBuffers>());
const QUERYBUF: u64 = ioc(RW, 9, size_of::<Buffer>());
const QBUF: u64 = ioc(RW, 15, size_of::<Buffer>());
const EXPBUF: u64 = ioc(RW, 16, size_of::<ExportBuffer>());
const DQBUF: u64 = ioc(RW, 17, size_of::<Buffer>());
const STREAMON: u64 = ioc(W, 18, size_of::<i32>());
const G_CTRL: u64 = ioc(RW, 27, size_of::<Control>());
const QUERYCTRL: u64 = ioc(RW, 36, size_of::<QueryControl>());
const QUERYMENU: u64 = ioc(RW, 37, size_of::<QueryMenu>());
const ENUM_FRAMESIZES: u64 = ioc(RW, 74, size_of::<FrameSize>());
const DQEVENT: u64 = ioc(R, 89, size_of::<Event>());
const SUBSCRIBE_EVENT: u64 = ioc(W, 90, size_of::<EventSubscription>());
const G_SELECTION: u64 = ioc(RW, 94, size_of::<Selection>());

/// `_IOW('b', 0, struct dma_buf_sync)`, a 64-bit word of flags.
const DMA_BUF_IOCTL_SYNC: u64 = 0x4008_6200;

const _: () = {
    assert!(size_of::<Format>() == 208);
    assert!(size_of::<Buffer>() == 88);
    assert!(size_of::<Event>() == 136);
    assert!(QBUF == 0xc058_560f);
    assert!(DQEVENT == 0x8088_5659);
    assert!(G_SELECTION == 0xc040_565e);
    assert!(QUERYCTRL == 0xc044_5624);
    assert!(QUERYMENU == 0xc02c_5625);
    assert!(ENUM_FRAMESIZES == 0xc02c_564a);
};

fn zeroed<T>() -> T {
    // SAFETY: every type used here is plain data for which zero is valid.
    unsafe { std::mem::zeroed() }
}

fn ioctl<T>(fd: RawFd, request: u64, arg: &mut T) -> io::Result<()> {
    loop {
        // SAFETY: `arg` is the structure `request` names, sized into it.
        if unsafe { libc::ioctl(fd, request as _, arg as *mut T) } >= 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

fn context(error: io::Error, what: &str) -> io::Error {
    io::Error::new(error.kind(), format!("{what}: {error}"))
}

struct Mapping {
    pointer: *mut u8,
    length: usize,
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: mapped by us with this length.
        unsafe { libc::munmap(self.pointer.cast(), self.length) };
    }
}

/// How the decoded frames lie in their buffers.
#[derive(Clone, Copy, Debug)]
struct FrameLayout {
    stride: u32,
    /// Where the interleaved chroma plane starts.
    chroma_offset: u32,
    /// Rows of luma, the ones below the picture included.
    rows: u32,
    /// The picture's rectangle in the buffer: x, y, width, height.
    visible: [u32; 4],
    color: Color,
}

pub struct V4l2Decoder {
    fd: OwnedFd,
    node: PathBuf,
    bitstream: Vec<Mapping>,
    free_bitstream: Vec<u32>,
    queued_bitstream: usize,
    /// One exported DMA-BUF per CAPTURE buffer, by index.
    frames: Vec<OwnedFd>,
    queued_frames: usize,
    /// CAPTURE buffers to have beyond the decoder's minimum.
    spare_frames: u32,
    layout: Option<FrameLayout>,
    /// How many samples went in, over all loops.
    position: u64,
    scratch: Vec<u8>,
}

fn formats(fd: RawFd, kind: u32) -> Vec<u32> {
    (0..)
        .map_while(|index| {
            let mut desc: FmtDesc = zeroed();
            desc.index = index;
            desc.kind = kind;
            ioctl(fd, ENUM_FMT, &mut desc)
                .ok()
                .map(|_| desc.pixelformat)
        })
        .collect()
}

fn open_node(node: &Path) -> io::Result<OwnedFd> {
    let path = CString::new(node.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: a valid C string.
    let fd = unsafe {
        libc::open(
            path.as_ptr(),
            libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: just opened.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Every V4L2 device, those named as decoders first and as encoders last.
///
/// Opening a node may power up the hardware behind it, and closing it
/// powers that down again, so the likely ones come first.
fn nodes() -> Vec<PathBuf> {
    // Without a V4L2 device the folder is missing.
    let mut nodes = fs::read_dir("/sys/class/video4linux")
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok())
        .map(|entry| {
            let name = fs::read_to_string(entry.path().join("name")).unwrap_or_default();
            (likelihood(&name), Path::new("/dev").join(entry.file_name()))
        })
        .collect::<Vec<_>>();
    nodes.sort();
    nodes.into_iter().map(|(_, node)| node).collect()
}

/// Where a device called `name` comes in the search for a decoder.
fn likelihood(name: &str) -> u8 {
    let name = name.to_ascii_lowercase();
    if name.contains("dec") {
        0
    } else if name.contains("enc") {
        2
    } else {
        1
    }
}

fn pixel_format(codec: Codec) -> u32 {
    match codec {
        Codec::H264 => PIX_FMT_H264,
        Codec::Hevc => PIX_FMT_HEVC,
    }
}

/// The first memory-to-memory decoder that takes `codec` and gives NV12.
fn find_decoder(codec: u32) -> Option<(PathBuf, OwnedFd)> {
    for node in nodes() {
        let Ok(fd) = open_node(&node) else {
            continue;
        };
        let mut cap: Capability = zeroed();
        if ioctl(fd.as_raw_fd(), QUERYCAP, &mut cap).is_err() {
            continue;
        }
        let caps = if cap.capabilities & CAP_DEVICE_CAPS != 0 {
            cap.device_caps
        } else {
            cap.capabilities
        };
        if caps & CAP_VIDEO_M2M_MPLANE != 0
            && formats(fd.as_raw_fd(), TYPE_OUTPUT_MPLANE).contains(&codec)
            && formats(fd.as_raw_fd(), TYPE_CAPTURE_MPLANE).contains(&PIX_FMT_NV12)
        {
            return Some((node, fd));
        }
    }
    None
}

/// Whether the decoder's list of profiles has the track's. A decoder
/// without the list, or a stream that does not say, is given the benefit.
fn takes_profile(fd: RawFd, track: &Track) -> bool {
    let Some(profile) = track.profile else {
        return true;
    };
    // Numbers of V4L2's menus. An 8-bit stream may call itself Main 10.
    let (control, wanted): (u32, &[u32]) = match (track.codec, profile) {
        (Codec::H264, 66 | CONSTRAINED_BASELINE) => (CID_H264_PROFILE, &[0, 1]),
        (Codec::H264, 77) => (CID_H264_PROFILE, &[2]),
        (Codec::H264, 100) => (CID_H264_PROFILE, &[4, 17]),
        (Codec::Hevc, 1..=3) => (CID_HEVC_PROFILE, &[0, 1, 2]),
        _ => return true,
    };
    let mut query: QueryControl = zeroed();
    query.id = control;
    if ioctl(fd, QUERYCTRL, &mut query).is_err() {
        return true;
    }
    wanted.iter().any(|&index| {
        let mut menu: QueryMenu = zeroed();
        menu.id = control;
        menu.index = index;
        ioctl(fd, QUERYMENU, &mut menu).is_ok()
    })
}

/// Refuses a size outside the ones the decoder names, if it names any.
fn check_size(fd: RawFd, track: &Track) -> Result<(), Refusal> {
    let mut greatest = [0, 0];
    let (width, height) = (track.width, track.height);
    let (shown_width, shown_height) = track.upright_size();
    for index in 0..64 {
        let mut size: FrameSize = zeroed();
        size.index = index;
        size.pixel_format = pixel_format(track.codec);
        if ioctl(fd, ENUM_FRAMESIZES, &mut size).is_err() {
            break;
        }
        // One size, or a range of them.
        let ([least_width, least_height], most) = if size.kind == FRMSIZE_DISCRETE {
            ([1, 1], [size.size[0], size.size[1]])
        } else {
            ([size.size[0], size.size[3]], [size.size[1], size.size[4]])
        };
        if width < least_width || height < least_height {
            return Err(Refusal::TooSmall(shown_width, shown_height));
        }
        greatest = [greatest[0].max(most[0]), greatest[1].max(most[1])];
    }
    if greatest != [0, 0] && (width > greatest[0] || height > greatest[1]) {
        return Err(Refusal::TooLarge(shown_width, shown_height));
    }
    Ok(())
}

/// Whether a V4L2 decoder is there and takes `track`, by what it says of
/// itself. Nothing is decoded; false without a decoder for the codec.
pub fn check(track: &Track) -> Result<bool, Refusal> {
    let Some((_, fd)) = find_decoder(pixel_format(track.codec)) else {
        return Ok(false);
    };
    check_track(fd.as_raw_fd(), track)?;
    Ok(true)
}

/// Refuses a track outside what an open decoder for its codec names.
fn check_track(fd: RawFd, track: &Track) -> Result<(), Refusal> {
    check_size(fd, track)?;
    if takes_profile(fd, track) {
        Ok(())
    } else {
        Err(Refusal::Profile)
    }
}

/// What the decoder said, besides frames.
enum Notice {
    /// The CAPTURE format is known or changed: frames come once
    /// `setup_frames` ran.
    SourceChange,
    EndOfStream,
}

/// A buffer the decoder is done with.
struct Dequeued {
    index: u32,
    flags: u32,
    bytesused: u32,
    /// The time its sample was queued with, from a decoder that copies it.
    timestamp: Option<i64>,
}

impl V4l2Decoder {
    /// Opens the decoder for `track` at the coded size and starts its OUTPUT
    /// queue, to keep `spare_frames` frames out of the decoder at once. None
    /// when no V4L2 decoder takes the video.
    pub fn open(track: &Track, spare_frames: u32) -> io::Result<Option<Self>> {
        let codec = pixel_format(track.codec);
        let Some((node, fd)) = find_decoder(codec) else {
            return Ok(None);
        };
        let bitstream_size = track.bitstream_size().max(512 * 1024);
        let raw = fd.as_raw_fd();
        check_track(raw, track)?;

        let mut format: Format = zeroed();
        format.kind = TYPE_OUTPUT_MPLANE;
        // SAFETY: the multi-planar member of a zeroed union.
        let pix = unsafe { &mut format.fmt.pix_mp };
        pix.width = track.width;
        pix.height = track.height;
        pix.pixelformat = codec;
        pix.num_planes = 1;
        pix.plane_fmt[0].sizeimage = bitstream_size as u32;
        ioctl(raw, S_FMT, &mut format).map_err(|e| context(e, "set the bitstream format"))?;

        for kind in [EVENT_SOURCE_CHANGE, EVENT_EOS] {
            let mut subscription: EventSubscription = zeroed();
            subscription.kind = kind;
            ioctl(raw, SUBSCRIBE_EVENT, &mut subscription)
                .map_err(|e| context(e, "subscribe to decoder events"))?;
        }

        let mut request: RequestBuffers = zeroed();
        request.count = OUTPUT_BUFFERS;
        request.kind = TYPE_OUTPUT_MPLANE;
        request.memory = MEMORY_MMAP;
        ioctl(raw, REQBUFS, &mut request).map_err(|e| context(e, "allocate bitstream buffers"))?;
        let mut bitstream = Vec::new();
        for index in 0..request.count {
            let mut planes = [zeroed::<Plane>(); 1];
            let mut buffer: Buffer = zeroed();
            buffer.index = index;
            buffer.kind = TYPE_OUTPUT_MPLANE;
            buffer.memory = MEMORY_MMAP;
            buffer.planes = planes.as_mut_ptr();
            buffer.length = 1;
            ioctl(raw, QUERYBUF, &mut buffer)
                .map_err(|e| context(e, "query a bitstream buffer"))?;
            let length = planes[0].length as usize;
            // SAFETY: maps the buffer the driver just described.
            let pointer = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    length,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    raw,
                    planes[0].m as libc::off_t,
                )
            };
            if pointer == libc::MAP_FAILED {
                return Err(context(
                    io::Error::last_os_error(),
                    "map a bitstream buffer",
                ));
            }
            bitstream.push(Mapping {
                pointer: pointer.cast(),
                length,
            });
        }
        let mut kind = TYPE_OUTPUT_MPLANE as i32;
        ioctl(raw, STREAMON, &mut kind).map_err(|e| context(e, "start the bitstream queue"))?;

        Ok(Some(Self {
            fd,
            node,
            free_bitstream: (0..bitstream.len() as u32).rev().collect(),
            bitstream,
            queued_bitstream: 0,
            frames: Vec::new(),
            queued_frames: 0,
            spare_frames,
            layout: None,
            position: 0,
            scratch: Vec::new(),
        }))
    }

    fn raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    /// Whether either queue holds buffers, so polling the decoder can wake.
    fn busy(&self) -> bool {
        self.queued_bitstream > 0 || self.queued_frames > 0
    }

    fn has_free_bitstream(&self) -> bool {
        !self.free_bitstream.is_empty()
    }

    /// Fills a free bitstream buffer with `fill`, which returns the bytes it
    /// wrote, and queues it. Its picture comes back with `timestamp`, in
    /// microseconds.
    fn queue_bitstream(
        &mut self,
        timestamp: i64,
        fill: impl FnOnce(&mut [u8]) -> io::Result<usize>,
    ) -> io::Result<()> {
        let index = *self.free_bitstream.last().expect("a free bitstream buffer");
        let mapping = &self.bitstream[index as usize];
        // SAFETY: the mapping lives as long as self and the driver does not
        // touch a buffer that is not queued.
        let memory = unsafe { std::slice::from_raw_parts_mut(mapping.pointer, mapping.length) };
        let used = fill(memory)?;
        let mut planes = [zeroed::<Plane>(); 1];
        planes[0].bytesused = used as u32;
        planes[0].length = mapping.length as u32;
        let mut buffer: Buffer = zeroed();
        buffer.index = index;
        buffer.kind = TYPE_OUTPUT_MPLANE;
        buffer.memory = MEMORY_MMAP;
        buffer.timestamp = [timestamp / 1_000_000, timestamp % 1_000_000];
        buffer.planes = planes.as_mut_ptr();
        buffer.length = 1;
        ioctl(self.raw_fd(), QBUF, &mut buffer).map_err(|e| context(e, "queue bitstream"))?;
        self.free_bitstream.pop();
        self.queued_bitstream += 1;
        Ok(())
    }

    fn dequeue(&mut self, kind: u32) -> io::Result<Option<Dequeued>> {
        let mut planes = [zeroed::<Plane>(); 1];
        let mut buffer: Buffer = zeroed();
        buffer.kind = kind;
        buffer.memory = MEMORY_MMAP;
        buffer.planes = planes.as_mut_ptr();
        buffer.length = 1;
        match ioctl(self.raw_fd(), DQBUF, &mut buffer) {
            Ok(()) => Ok(Some(Dequeued {
                index: buffer.index,
                flags: buffer.flags,
                bytesused: planes[0].bytesused,
                timestamp: (buffer.flags & BUF_FLAG_TIMESTAMP_MASK == BUF_FLAG_TIMESTAMP_COPY)
                    .then(|| buffer.timestamp[0] * 1_000_000 + buffer.timestamp[1]),
            })),
            Err(error)
                if error.kind() == io::ErrorKind::WouldBlock
                    || error.raw_os_error() == Some(libc::EPIPE) =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// Takes back the bitstream buffers the decoder has read.
    fn reclaim_bitstream(&mut self) -> io::Result<()> {
        while let Some(buffer) = self.dequeue(TYPE_OUTPUT_MPLANE)? {
            self.queued_bitstream -= 1;
            self.free_bitstream.push(buffer.index);
        }
        Ok(())
    }

    /// Gives a frame's buffer back to the decoder to write into.
    fn queue_frame(&mut self, index: u32) -> io::Result<()> {
        let mut planes = [zeroed::<Plane>(); 1];
        let mut buffer: Buffer = zeroed();
        buffer.index = index;
        buffer.kind = TYPE_CAPTURE_MPLANE;
        buffer.memory = MEMORY_MMAP;
        buffer.planes = planes.as_mut_ptr();
        buffer.length = 1;
        ioctl(self.raw_fd(), QBUF, &mut buffer).map_err(|e| context(e, "queue a frame buffer"))?;
        self.queued_frames += 1;
        Ok(())
    }

    /// The next pending event.
    fn next_notice(&mut self) -> io::Result<Option<Notice>> {
        loop {
            let mut event: Event = zeroed();
            match ioctl(self.raw_fd(), DQEVENT, &mut event) {
                Ok(()) => match event.kind {
                    EVENT_SOURCE_CHANGE => return Ok(Some(Notice::SourceChange)),
                    EVENT_EOS => return Ok(Some(Notice::EndOfStream)),
                    _ => continue,
                },
                Err(error) if error.raw_os_error() == Some(libc::ENOENT) => return Ok(None),
                Err(error) => return Err(error),
            }
        }
    }

    /// Sets up NV12 frame buffers for the format the decoder found, exports
    /// each once and queues them all. Only for the first format: a later
    /// change of size is not handled.
    fn setup_frames(&mut self) -> io::Result<()> {
        let raw = self.raw_fd();
        let mut format: Format = zeroed();
        format.kind = TYPE_CAPTURE_MPLANE;
        ioctl(raw, G_FMT, &mut format).map_err(|e| context(e, "read the frame format"))?;
        // SAFETY: the driver filled the multi-planar member.
        if unsafe { format.fmt.pix_mp.pixelformat } != PIX_FMT_NV12 {
            format.fmt.pix_mp.pixelformat = PIX_FMT_NV12;
            ioctl(raw, S_FMT, &mut format).map_err(|e| context(e, "choose NV12 frames"))?;
        }
        // SAFETY: as above.
        let pix = unsafe { format.fmt.pix_mp };
        if pix.pixelformat != PIX_FMT_NV12 || pix.num_planes != 1 {
            return Err(io::Error::other("the decoder gives no single-buffer NV12"));
        }
        let stride = pix.plane_fmt[0].bytesperline;

        let mut selection: Selection = zeroed();
        selection.kind = TYPE_CAPTURE;
        selection.target = SEL_TGT_COMPOSE;
        let visible = match ioctl(raw, G_SELECTION, &mut selection) {
            Ok(()) => selection.r.map(|value| value.max(0) as u32),
            Err(_) => [0, 0, pix.width, pix.height],
        };

        let mut minimum = Control {
            id: CID_MIN_BUFFERS_FOR_CAPTURE,
            value: 0,
        };
        let minimum = match ioctl(raw, G_CTRL, &mut minimum) {
            Ok(()) => minimum.value.max(1) as u32,
            Err(_) => 4,
        };

        let mut request: RequestBuffers = zeroed();
        request.count = minimum + self.spare_frames;
        request.kind = TYPE_CAPTURE_MPLANE;
        request.memory = MEMORY_MMAP;
        ioctl(raw, REQBUFS, &mut request).map_err(|e| context(e, "allocate frame buffers"))?;
        for index in 0..request.count {
            let mut export: ExportBuffer = zeroed();
            export.kind = TYPE_CAPTURE_MPLANE;
            export.index = index;
            export.flags = (libc::O_CLOEXEC | libc::O_RDWR) as u32;
            ioctl(raw, EXPBUF, &mut export).map_err(|e| context(e, "export a frame buffer"))?;
            // SAFETY: the driver just made this descriptor for us.
            self.frames.push(unsafe { OwnedFd::from_raw_fd(export.fd) });
        }
        for index in 0..request.count {
            self.queue_frame(index)?;
        }
        let mut kind = TYPE_CAPTURE_MPLANE as i32;
        ioctl(raw, STREAMON, &mut kind).map_err(|e| context(e, "start the frame queue"))?;

        let layout = FrameLayout {
            stride,
            // The chroma plane follows the luma plane's full height, as
            // FFmpeg and GStreamer read these buffers.
            chroma_offset: stride * pix.height,
            rows: pix.height,
            visible,
            color: Color {
                matrix: match pix.ycbcr_enc {
                    1 => Some(Matrix::Bt601),
                    2 => Some(Matrix::Bt709),
                    6 => Some(Matrix::Bt2020),
                    _ => None,
                },
                full_range: match pix.quantization {
                    1 => Some(true),
                    2 => Some(false),
                    _ => None,
                },
            },
        };
        self.layout = Some(layout);
        Ok(())
    }
}

impl Decoder for V4l2Decoder {
    fn describe(&self) -> String {
        let (visible, stride) = self
            .layout
            .map_or(([0; 4], 0), |layout| (layout.visible, layout.stride));
        format!(
            "{} decodes {}x{} frames (stride {stride}, {} buffers)",
            self.node.display(),
            visible[2],
            visible[3],
            self.frames.len(),
        )
    }

    /// The driver stops by itself once every frame buffer is decoded ahead
    /// or on screen.
    fn advance(&mut self, track: &Track) -> io::Result<()> {
        self.reclaim_bitstream()?;
        while self.has_free_bitstream() {
            let position = self.position;
            let index = track.sample(position);
            self.position += 1;
            let mut scratch = std::mem::take(&mut self.scratch);
            self.queue_bitstream(track.timestamp(position), |memory| {
                track.annex_b(index, index == track.range().start, &mut scratch, memory)
            })?;
            self.scratch = scratch;
        }
        while let Some(notice) = self.next_notice()? {
            match notice {
                Notice::SourceChange if self.layout.is_none() => self.setup_frames()?,
                Notice::SourceChange => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "the video changed size, which is not handled",
                    ));
                }
                Notice::EndOfStream => {}
            }
        }
        Ok(())
    }

    /// Empty and failed buffers, and pictures that only help decode others,
    /// go straight back to the decoder.
    fn next_frame(&mut self, track: &Track) -> io::Result<Option<u32>> {
        if self.frames.is_empty() {
            return Ok(None);
        }
        while let Some(buffer) = self.dequeue(TYPE_CAPTURE_MPLANE)? {
            self.queued_frames -= 1;
            let shows = buffer
                .timestamp
                .is_none_or(|timestamp| track.shows(track.sample(track.position(timestamp))));
            if buffer.bytesused == 0 || buffer.flags & BUF_FLAG_ERROR != 0 || !shows {
                if buffer.flags & BUF_FLAG_LAST == 0 {
                    self.queue_frame(buffer.index)?;
                }
                continue;
            }
            return Ok(Some(buffer.index));
        }
        Ok(None)
    }

    fn picture(&self, index: u32) -> Picture<'_> {
        let layout = self.layout.expect("a frame comes after its layout");
        let fd = self.frames[index as usize].as_fd();
        Picture {
            planes: [0, layout.chroma_offset].map(|offset| FramePlane {
                fd,
                offset,
                stride: layout.stride,
            }),
            modifier: None,
            visible: layout.visible,
            color: layout.color,
        }
    }

    /// V4L2's NV12 is plain rows, so the buffer is read as it is.
    fn read(&self, index: u32) -> io::Result<Nv12> {
        let layout = self.layout.expect("a frame comes after its layout");
        let fd = self.frames[index as usize].as_raw_fd();
        let length = layout.chroma_offset as usize
            + layout.stride as usize * layout.rows.div_ceil(2) as usize;
        // SAFETY: seeking a DMA-BUF tells its size and moves nothing.
        let size = unsafe { libc::lseek(fd, 0, libc::SEEK_END) };
        if size >= 0 && (size as u64) < length as u64 {
            return Err(io::Error::other("the frame is larger than its buffer"));
        }
        // SAFETY: maps a buffer of at least this length, for reading.
        let pointer = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                length,
                libc::PROT_READ,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if pointer == libc::MAP_FAILED {
            return Err(context(io::Error::last_os_error(), "map a frame"));
        }
        let mapping = Mapping {
            pointer: pointer.cast(),
            length,
        };
        let sync = |flags: u64| {
            let mut flags = flags;
            ioctl(fd, DMA_BUF_IOCTL_SYNC, &mut flags)
        };
        sync(DMA_BUF_SYNC_READ).map_err(|e| context(e, "read a frame"))?;
        // SAFETY: the mapping is this long and lives until after the copy.
        let memory = unsafe { std::slice::from_raw_parts(mapping.pointer, mapping.length) };
        let (luma, chroma) = memory.split_at(layout.chroma_offset as usize);
        let picture = Nv12::copy(
            [luma, chroma],
            [layout.stride as usize; 2],
            layout.visible,
            layout.color,
        );
        let _ = sync(DMA_BUF_SYNC_READ | DMA_BUF_SYNC_END);
        picture
    }

    fn release(&mut self, index: u32) -> io::Result<()> {
        self.queue_frame(index)
    }

    /// Polling a decoder with nothing queued reports an error at once; it
    /// has nothing to say then but events.
    fn poll(&self) -> Option<libc::pollfd> {
        Some(libc::pollfd {
            fd: self.raw_fd(),
            events: libc::POLLPRI
                | if self.busy() {
                    libc::POLLIN | libc::POLLOUT
                } else {
                    0
                },
            revents: 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::likelihood;

    #[test]
    fn decoders_are_opened_before_encoders_and_cameras() {
        let mut names = ["qcom-iris-encoder", "msm_vfe0_rdi0", "qcom-iris-decoder"];
        names.sort_by_key(|name| likelihood(name));
        assert_eq!(names[0], "qcom-iris-decoder");
        assert_eq!(names[2], "qcom-iris-encoder");
    }
}
