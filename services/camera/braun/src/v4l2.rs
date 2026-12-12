//! The V4L2 ioctls braun uses, with the kernel's structs laid out as the
//! kernel lays them: subdevice formats, controls, the capture side of a
//! video node, and memory-to-memory encoders.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::Path;

pub const fn iowr(kind: u8, nr: u8, size: usize) -> libc::c_ulong {
    (3 << 30)
        | ((size as libc::c_ulong) << 16)
        | ((kind as libc::c_ulong) << 8)
        | nr as libc::c_ulong
}

pub const fn ior(kind: u8, nr: u8, size: usize) -> libc::c_ulong {
    (2 << 30)
        | ((size as libc::c_ulong) << 16)
        | ((kind as libc::c_ulong) << 8)
        | nr as libc::c_ulong
}

pub const fn iow(kind: u8, nr: u8, size: usize) -> libc::c_ulong {
    (1 << 30)
        | ((size as libc::c_ulong) << 16)
        | ((kind as libc::c_ulong) << 8)
        | nr as libc::c_ulong
}

pub fn ioctl<T>(file: &File, request: libc::c_ulong, arg: &mut T) -> io::Result<()> {
    loop {
        // SAFETY: `arg` is the request's argument struct, laid out as the
        // kernel's, and lives across the call.
        let result = unsafe { libc::ioctl(file.as_raw_fd(), request, arg as *mut T) };
        if result >= 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

pub fn open(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", path.display())))
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MbusFormat {
    pub width: u32,
    pub height: u32,
    pub code: u32,
    pub field: u32,
    pub colorspace: u32,
    pub ycbcr_enc: u16,
    pub quantization: u16,
    pub xfer_func: u16,
    pub flags: u16,
    pub reserved: [u16; 10],
}

#[repr(C)]
#[derive(Default)]
struct SubdevFormat {
    which: u32,
    pad: u32,
    format: MbusFormat,
    stream: u32,
    reserved: [u32; 7],
}

#[repr(C)]
#[derive(Default)]
struct SubdevFrameSizeEnum {
    index: u32,
    pad: u32,
    code: u32,
    min_width: u32,
    max_width: u32,
    min_height: u32,
    max_height: u32,
    which: u32,
    stream: u32,
    reserved: [u32; 7],
}

#[repr(C)]
#[derive(Default)]
struct SubdevMbusCodeEnum {
    pad: u32,
    index: u32,
    code: u32,
    which: u32,
    flags: u32,
    stream: u32,
    reserved: [u32; 6],
}

#[repr(C)]
#[derive(Default)]
struct SubdevSelection {
    which: u32,
    pad: u32,
    target: u32,
    flags: u32,
    rect: Rect,
    stream: u32,
    reserved: [u32; 7],
}

const VIDIOC_SUBDEV_ENUM_MBUS_CODE: libc::c_ulong = iowr(b'V', 2, size_of::<SubdevMbusCodeEnum>());
const VIDIOC_SUBDEV_ENUM_FRAME_SIZE: libc::c_ulong =
    iowr(b'V', 74, size_of::<SubdevFrameSizeEnum>());
const VIDIOC_SUBDEV_G_FMT: libc::c_ulong = iowr(b'V', 4, size_of::<SubdevFormat>());
const VIDIOC_SUBDEV_S_FMT: libc::c_ulong = iowr(b'V', 5, size_of::<SubdevFormat>());
const VIDIOC_SUBDEV_G_SELECTION: libc::c_ulong = iowr(b'V', 61, size_of::<SubdevSelection>());
const SEL_TGT_NATIVE_SIZE: u32 = 3;
const SUBDEV_FORMAT_ACTIVE: u32 = 1;
pub const FIELD_NONE: u32 = 1;

/// The active format on `pad` of a subdevice.
pub fn subdev_format(subdev: &File, pad: u32) -> io::Result<MbusFormat> {
    let mut format = SubdevFormat {
        which: SUBDEV_FORMAT_ACTIVE,
        pad,
        ..Default::default()
    };
    ioctl(subdev, VIDIOC_SUBDEV_G_FMT, &mut format)?;
    Ok(format.format)
}

/// The size of the pixel array behind `pad` of a sensor, when its driver
/// says.
pub fn native_size(subdev: &File, pad: u32) -> Option<(u32, u32)> {
    let mut selection = SubdevSelection {
        which: SUBDEV_FORMAT_ACTIVE,
        pad,
        target: SEL_TGT_NATIVE_SIZE,
        ..Default::default()
    };
    ioctl(subdev, VIDIOC_SUBDEV_G_SELECTION, &mut selection).ok()?;
    let rect = selection.rect;
    (rect.width > 0 && rect.height > 0).then_some((rect.width, rect.height))
}

/// The media bus codes a subdevice gives on `pad`.
pub fn mbus_codes(subdev: &File, pad: u32) -> Vec<u32> {
    let mut codes = Vec::new();
    for index in 0..64 {
        let mut code = SubdevMbusCodeEnum {
            pad,
            index,
            which: SUBDEV_FORMAT_ACTIVE,
            ..Default::default()
        };
        if ioctl(subdev, VIDIOC_SUBDEV_ENUM_MBUS_CODE, &mut code).is_err() {
            break;
        }
        if !codes.contains(&code.code) {
            codes.push(code.code);
        }
    }
    codes
}

/// The frame sizes a subdevice gives in `code` on `pad`: its modes.
pub fn frame_sizes(subdev: &File, pad: u32, code: u32) -> Vec<(u32, u32)> {
    let mut sizes = Vec::new();
    for index in 0..64 {
        let mut size = SubdevFrameSizeEnum {
            index,
            pad,
            code,
            which: SUBDEV_FORMAT_ACTIVE,
            ..Default::default()
        };
        if ioctl(subdev, VIDIOC_SUBDEV_ENUM_FRAME_SIZE, &mut size).is_err() {
            break;
        }
        // A range is its largest size: sensors list fixed modes.
        let found = (size.max_width, size.max_height);
        if found.0 > 0 && found.1 > 0 && !sizes.contains(&found) {
            sizes.push(found);
        }
    }
    sizes
}

pub fn set_subdev_format(
    subdev: &File,
    pad: u32,
    width: u32,
    height: u32,
    code: u32,
) -> io::Result<()> {
    let mut format = SubdevFormat {
        which: SUBDEV_FORMAT_ACTIVE,
        pad,
        format: MbusFormat {
            width,
            height,
            code,
            field: FIELD_NONE,
            ..Default::default()
        },
        ..Default::default()
    };
    ioctl(subdev, VIDIOC_SUBDEV_S_FMT, &mut format)
}

/// Control IDs.
pub mod cid {
    pub const EXPOSURE: u32 = 0x0098_0911;
    pub const MIN_BUFFERS_FOR_OUTPUT: u32 = 0x0098_0928;
    pub const FOCUS_ABSOLUTE: u32 = 0x009a_090a;
    pub const CAMERA_ORIENTATION: u32 = 0x009a_0922;
    pub const CAMERA_SENSOR_ROTATION: u32 = 0x009a_0923;
    pub const VBLANK: u32 = 0x009e_0901;
    pub const HBLANK: u32 = 0x009e_0902;
    pub const ANALOGUE_GAIN: u32 = 0x009e_0903;
    pub const PIXEL_RATE: u32 = 0x009f_0902;
    // Stateful encoders: the codec class.
    pub const B_FRAMES: u32 = 0x0099_09ca;
    pub const GOP_SIZE: u32 = 0x0099_09cb;
    pub const BITRATE_MODE: u32 = 0x0099_09ce;
    pub const BITRATE: u32 = 0x0099_09cf;
    pub const BITRATE_PEAK: u32 = 0x0099_09d0;
    pub const HEADER_MODE: u32 = 0x0099_09d8;
    pub const FORCE_KEY_FRAME: u32 = 0x0099_09e5;
    pub const H264_LEVEL: u32 = 0x0099_0a67;
    pub const H264_PROFILE: u32 = 0x0099_0a6b;
    pub const HEVC_PROFILE: u32 = 0x0099_0b67;
    pub const HEVC_LEVEL: u32 = 0x0099_0b68;
    pub const PREPEND_SPSPPS_TO_IDR: u32 = 0x0099_0b84;
}

#[repr(C)]
struct QueryExtCtrl {
    id: u32,
    kind: u32,
    name: [u8; 32],
    minimum: i64,
    maximum: i64,
    step: u64,
    default_value: i64,
    flags: u32,
    elem_size: u32,
    elems: u32,
    nr_of_dims: u32,
    dims: [u32; 4],
    reserved: [u32; 32],
}

#[repr(C, packed)]
struct ExtControl {
    id: u32,
    size: u32,
    reserved2: u32,
    value: [u8; 8],
}

#[repr(C)]
struct ExtControls {
    which: u32,
    count: u32,
    error_idx: u32,
    request_fd: i32,
    reserved: u32,
    controls: *mut ExtControl,
}

#[repr(C)]
struct Control {
    id: u32,
    value: i32,
}

const VIDIOC_S_CTRL: libc::c_ulong = iowr(b'V', 28, size_of::<Control>());
const VIDIOC_G_EXT_CTRLS: libc::c_ulong = iowr(b'V', 71, size_of::<ExtControls>());
const VIDIOC_QUERY_EXT_CTRL: libc::c_ulong = iowr(b'V', 103, size_of::<QueryExtCtrl>());
const CTRL_TYPE_INTEGER64: u32 = 5;
const CTRL_WHICH_CUR_VAL: u32 = 0;

/// What values a control takes.
#[derive(Clone, Copy, Debug)]
pub struct Range {
    pub min: i64,
    pub max: i64,
    pub step: i64,
    pub default: i64,
}

fn query(file: &File, id: u32) -> io::Result<QueryExtCtrl> {
    // SAFETY: all-zero is a valid QueryExtCtrl.
    let mut query: QueryExtCtrl = unsafe { std::mem::zeroed() };
    query.id = id;
    ioctl(file, VIDIOC_QUERY_EXT_CTRL, &mut query)?;
    Ok(query)
}

/// The range of control `id`; an error if the device has no such control.
pub fn range(file: &File, id: u32) -> io::Result<Range> {
    let query = query(file, id)?;
    Ok(Range {
        min: query.minimum,
        max: query.maximum,
        step: query.step.max(1) as i64,
        default: query.default_value,
    })
}

/// The current value of control `id`.
pub fn value(file: &File, id: u32) -> io::Result<i64> {
    let wide = query(file, id)?.kind == CTRL_TYPE_INTEGER64;
    let mut control = ExtControl {
        id,
        size: 0,
        reserved2: 0,
        value: [0; 8],
    };
    let mut controls = ExtControls {
        which: CTRL_WHICH_CUR_VAL,
        count: 1,
        error_idx: 0,
        request_fd: 0,
        reserved: 0,
        controls: &mut control,
    };
    ioctl(file, VIDIOC_G_EXT_CTRLS, &mut controls)?;
    let bytes = control.value;
    Ok(if wide {
        i64::from_le_bytes(bytes)
    } else {
        i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as i64
    })
}

pub fn set(file: &File, id: u32, value: i32) -> io::Result<()> {
    let mut control = Control { id, value };
    ioctl(file, VIDIOC_S_CTRL, &mut control)
}

// The capture side of a video node, multi-planar, memory-mapped.

#[repr(C, packed)]
#[derive(Clone, Copy, Default)]
pub struct PlaneFormat {
    pub sizeimage: u32,
    pub bytesperline: u32,
    pub reserved: [u16; 6],
}

#[repr(C, packed)]
#[derive(Clone, Copy, Default)]
pub struct PixFormatMplane {
    pub width: u32,
    pub height: u32,
    pub pixelformat: u32,
    pub field: u32,
    pub colorspace: u32,
    pub planes: [PlaneFormat; 8],
    pub num_planes: u8,
    pub flags: u8,
    pub ycbcr_enc: u8,
    pub quantization: u8,
    pub xfer_func: u8,
    pub reserved: [u8; 7],
}

#[repr(C)]
pub struct Format {
    pub kind: u32,
    pub _pad: u32,
    pub pix: PixFormatMplane,
    // The kernel's union is 200 bytes and 8-byte aligned.
    pub _rest: [u8; 200 - std::mem::size_of::<PixFormatMplane>()],
    pub _align: [u64; 0],
}

#[repr(C)]
#[derive(Default)]
pub struct RequestBuffers {
    pub count: u32,
    pub kind: u32,
    pub memory: u32,
    pub capabilities: u32,
    pub flags: u8,
    pub reserved: [u8; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Plane {
    pub bytesused: u32,
    pub length: u32,
    pub mem_offset: u64,
    pub data_offset: u32,
    pub reserved: [u32; 11],
}

#[repr(C)]
pub struct Buffer {
    pub index: u32,
    pub kind: u32,
    pub bytesused: u32,
    pub flags: u32,
    pub field: u32,
    pub timestamp: libc::timeval,
    pub timecode: [u32; 4],
    pub sequence: u32,
    pub memory: u32,
    pub planes: *mut Plane,
    pub length: u32,
    pub reserved2: u32,
    pub request_fd: i32,
}

#[repr(C)]
#[derive(Default)]
pub struct ExportBuffer {
    pub kind: u32,
    pub index: u32,
    pub plane: u32,
    pub flags: u32,
    pub fd: i32,
    pub reserved: [u32; 11],
}

pub const VIDIOC_S_FMT: libc::c_ulong = iowr(b'V', 5, size_of::<Format>());
pub const VIDIOC_REQBUFS: libc::c_ulong = iowr(b'V', 8, size_of::<RequestBuffers>());
pub const VIDIOC_QUERYBUF: libc::c_ulong = iowr(b'V', 9, size_of::<Buffer>());
pub const VIDIOC_QBUF: libc::c_ulong = iowr(b'V', 15, size_of::<Buffer>());
pub const VIDIOC_EXPBUF: libc::c_ulong = iowr(b'V', 16, size_of::<ExportBuffer>());
pub const VIDIOC_DQBUF: libc::c_ulong = iowr(b'V', 17, size_of::<Buffer>());
pub const VIDIOC_STREAMON: libc::c_ulong = iow(b'V', 18, size_of::<i32>());
pub const VIDIOC_STREAMOFF: libc::c_ulong = iow(b'V', 19, size_of::<i32>());

pub const BUF_TYPE_VIDEO_CAPTURE_MPLANE: u32 = 9;
pub const BUF_TYPE_VIDEO_OUTPUT_MPLANE: u32 = 10;
pub const MEMORY_MMAP: u32 = 1;
pub const MEMORY_FLAG_NON_COHERENT: u8 = 1;
pub const BUF_FLAG_KEYFRAME: u32 = 0x0000_0008;
pub const BUF_FLAG_ERROR: u32 = 0x0000_0040;
pub const BUF_FLAG_LAST: u32 = 0x0010_0000;

// What a video node is: its capabilities and the formats it takes.

#[repr(C)]
pub struct Capability {
    pub driver: [u8; 16],
    pub card: [u8; 32],
    pub bus_info: [u8; 32],
    pub version: u32,
    pub capabilities: u32,
    pub device_caps: u32,
    pub reserved: [u32; 3],
}

pub const CAP_VIDEO_M2M_MPLANE: u32 = 0x0000_4000;
pub const CAP_STREAMING: u32 = 0x0400_0000;
pub const CAP_DEVICE_CAPS: u32 = 0x8000_0000;

#[repr(C)]
pub struct FmtDesc {
    pub index: u32,
    pub kind: u32,
    pub flags: u32,
    pub description: [u8; 32],
    pub pixelformat: u32,
    pub mbus_code: u32,
    pub reserved: [u32; 3],
}

pub const FMT_FLAG_COMPRESSED: u32 = 1;

pub const VIDIOC_QUERYCAP: libc::c_ulong = ior(b'V', 0, size_of::<Capability>());
pub const VIDIOC_ENUM_FMT: libc::c_ulong = iowr(b'V', 2, size_of::<FmtDesc>());
pub const VIDIOC_G_FMT: libc::c_ulong = iowr(b'V', 4, size_of::<Format>());

/// A buffer's timestamp in microseconds.
// time_t is 32 bits on some targets.
#[allow(clippy::unnecessary_cast, clippy::useless_conversion)]
pub fn micros(time: libc::timeval) -> i64 {
    time.tv_sec as i64 * 1_000_000 + time.tv_usec as i64
}

/// A NUL-padded string from a kernel struct.
pub fn text(bytes: &[u8]) -> String {
    let end = bytes
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

/// What the node at `file` can do, and its driver's and card's names.
pub fn capability(file: &File) -> io::Result<Capability> {
    // SAFETY: all-zero is a valid Capability.
    let mut capability: Capability = unsafe { std::mem::zeroed() };
    ioctl(file, VIDIOC_QUERYCAP, &mut capability)?;
    Ok(capability)
}

/// The pixel formats of buffer type `kind`, with their flags.
pub fn formats(file: &File, kind: u32) -> Vec<(u32, u32)> {
    let mut formats = Vec::new();
    for index in 0.. {
        // SAFETY: all-zero is a valid FmtDesc.
        let mut desc: FmtDesc = unsafe { std::mem::zeroed() };
        desc.index = index;
        desc.kind = kind;
        if ioctl(file, VIDIOC_ENUM_FMT, &mut desc).is_err() {
            break;
        }
        formats.push((desc.pixelformat, desc.flags));
    }
    formats
}

// Memory-to-memory encoders: frame rate, visible rectangle, stop.

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Fract {
    pub numerator: u32,
    pub denominator: u32,
}

#[repr(C)]
pub struct StreamParm {
    pub kind: u32,
    pub capability: u32,
    pub mode: u32,
    pub timeperframe: Fract,
    pub extendedmode: u32,
    pub buffers: u32,
    pub reserved: [u32; 4],
    // The kernel's union is 200 bytes.
    pub _rest: [u8; 160],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
}

#[repr(C)]
#[derive(Default)]
pub struct Selection {
    pub kind: u32,
    pub target: u32,
    pub flags: u32,
    pub rect: Rect,
    pub reserved: [u32; 9],
}

#[repr(C)]
#[derive(Default)]
pub struct EncoderCmd {
    pub cmd: u32,
    pub flags: u32,
    pub data: [u32; 8],
}

pub const VIDIOC_S_PARM: libc::c_ulong = iowr(b'V', 22, size_of::<StreamParm>());
pub const VIDIOC_ENCODER_CMD: libc::c_ulong = iowr(b'V', 77, size_of::<EncoderCmd>());
pub const VIDIOC_S_SELECTION: libc::c_ulong = iowr(b'V', 95, size_of::<Selection>());
pub const SEL_TGT_CROP: u32 = 0;
pub const ENC_CMD_STOP: u32 = 1;

const _: () = assert!(size_of::<SubdevFormat>() == 88);
const _: () = assert!(size_of::<SubdevFrameSizeEnum>() == 64);
const _: () = assert!(size_of::<SubdevSelection>() == 64);
const _: () = assert!(size_of::<QueryExtCtrl>() == 232);
const _: () = assert!(size_of::<ExtControl>() == 20);
const _: () = assert!(size_of::<ExtControls>() == 32);
const _: () = assert!(size_of::<Format>() == 208);
const _: () = assert!(size_of::<Buffer>() == 88);
const _: () = assert!(size_of::<Plane>() == 64);
const _: () = assert!(size_of::<ExportBuffer>() == 64);
const _: () = assert!(size_of::<Capability>() == 104);
const _: () = assert!(size_of::<FmtDesc>() == 64);
const _: () = assert!(size_of::<StreamParm>() == 204);
const _: () = assert!(size_of::<Selection>() == 64);
const _: () = assert!(size_of::<EncoderCmd>() == 40);
