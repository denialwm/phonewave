//! The session between braun and one client, over the socket `Connect`
//! returns: SOCK_SEQPACKET, one message per packet, little-endian, its
//! first byte its kind. File descriptors travel beside a message. Previews
//! are in memory braun shares when a camera opens, in slots the client
//! hands back once it has read them.

use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};

/// White balance mode requested by a client.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WbMode {
    #[default]
    Auto,
    Daylight,
    Cloudy,
    Shade,
    Tungsten,
    Fluorescent,
    Kelvin(u32),
}

impl WbMode {
    /// Target colour temperature in kelvin for manual modes, or `None` for auto.
    pub fn kelvin(self) -> Option<f32> {
        match self {
            WbMode::Auto => None,
            WbMode::Daylight => Some(5500.0),
            WbMode::Cloudy => Some(6500.0),
            WbMode::Shade => Some(7500.0),
            WbMode::Tungsten => Some(3000.0),
            WbMode::Fluorescent => Some(4200.0),
            WbMode::Kelvin(k) => Some(k.clamp(2000, 10_000) as f32),
        }
    }
}

/// Focus control mode requested by a client.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum FocusMode {
    #[default]
    Auto,
    Continuous,
    Macro,
    Infinity,
    /// Manual lens position normalized to 0.0 (far) ..= 1.0 (near).
    Manual(f32),
}

/// Still-photo capture pipeline mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CaptureMode {
    #[default]
    Hdr,
    Fast,
    Night,
    Dro,
}

/// How braun turns the live preview and captured photos relative to the
/// camera's natural mount orientation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OrientationMode {
    /// Follow the device's `braun/orientation` policy.
    #[default]
    Device,
    /// Keep the preview at the camera's natural mount orientation while
    /// turning captured photos (JPEG and DNG) for a device held `device_turn`
    /// degrees clockwise from upright (`0`, `90`, `180`, `270`).
    FixedPreview { device_turn: u16 },
}

impl OrientationMode {
    /// Rounds any clockwise angle in degrees to `0`, `90`, `180`, or `270`.
    pub fn normalize_turn(turn: u16) -> u16 {
        match ((u32::from(turn) % 360) + 45) / 90 % 4 {
            1 => 90,
            2 => 180,
            3 => 270,
            _ => 0,
        }
    }
}

/// Hardware LED flash / torch mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FlashMode {
    #[default]
    Off,
    Auto,
    On,
    Torch,
}

/// Optional Hexagon NPU neural image denoising (`NAFNet-SIDD-width32` via `npud`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NpuDenoise {
    #[default]
    Off,
    LowLight,
    On,
}

/// Geographic coordinates embedded in photo EXIF metadata.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GpsTag {
    pub latitude: f64,
    pub longitude: f64,
    pub altitude: Option<f64>,
    pub timestamp: i64,
}

/// Per-capture still photo configuration.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CaptureConfig {
    pub mode: CaptureMode,
    pub jpeg_quality: u8,
    pub mirror_photo: bool,
    pub flash: FlashMode,
    pub gps: Option<GpsTag>,
    /// Actively brighten dim/dark scenes using longer real optical exposure,
    /// multi-stop highlight recovery, and stronger local shadow lifting.
    pub brighten_low_light: bool,
    /// Optional Hexagon NPU neural denoising pass on top of the classical ISP.
    pub npu_denoise: NpuDenoise,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            mode: CaptureMode::Hdr,
            jpeg_quality: 92,
            mirror_photo: false,
            flash: FlashMode::Off,
            gps: None,
            brighten_low_light: false,
            npu_denoise: NpuDenoise::Off,
        }
    }
}

/// Live camera state sent periodically and after control changes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Telemetry {
    pub exposure_us: u32,
    pub gain: f32,
    pub digital_gain: f32,
    pub wb_kelvin: u32,
    pub focus_pos: f32,
    pub focusing: bool,
    pub ae_locked: bool,
    pub af_locked: bool,
    pub awb_locked: bool,
    pub ev: f32,
    pub min_exposure_us: u32,
    pub max_exposure_us: u32,
    pub max_gain: f32,
    pub has_flash: bool,
    pub low_light: bool,
}

/// What a client asks.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// Open camera `id`, closing the one open.
    Open(String),
    Close,
    /// Focus on this point of the preview, 0 to 1 across and down.
    Focus(f32, f32),
    /// Crop the middle `1 / zoom` of the frame, in the preview, its
    /// metering and the photos.
    Zoom(f32),
    /// Take photo `shot`. Descriptors beside this message:
    /// 1 fd: `[jpeg]`
    /// 2 fds: `[jpeg, dng]`
    /// 3 fds: `[jpeg, raw, notes]`
    /// 4 fds: `[jpeg, dng, raw, notes]`
    /// With a size, the photo is the middle of the frame at its aspect ratio,
    /// scaled to it; it follows the shot, so a braun that knows no size takes
    /// the full photo.
    Shoot(u32, Option<(u32, u32)>),
    /// The client has read the frame in this slot.
    Release(u32),
    /// Exposure compensation in EV stops (clamped to -3.0..=3.0).
    SetEv(f32),
    /// Spot metering point in preview 0..1 space, or `None` for matrix metering.
    Meter(Option<(f32, f32)>),
    /// Lock auto exposure, auto focus, and/or auto white balance.
    SetLocks {
        ae: bool,
        af: bool,
        awb: bool,
    },
    /// Override exposure time and/or analogue gain (`None` leaves that axis on auto).
    SetManualExposure {
        exposure_us: Option<u32>,
        gain: Option<f32>,
    },
    /// White balance mode.
    SetWhiteBalance(WbMode),
    /// Focus control mode.
    SetFocusMode(FocusMode),
    /// Still photo capture settings.
    SetCapture(CaptureConfig),
    /// Control how the preview and captured photos follow device rotation.
    SetOrientation(OrientationMode),
}

/// What braun says.
#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    /// Sent at open and again if rotation swaps width and height.
    /// Frames come in `slots` slots of `slot_bytes` each
    /// in the memory beside this message; the camera's frame is `width` x
    /// `height` upright, and it can focus if it has a `lens`.
    Opened {
        width: u32,
        height: u32,
        lens: bool,
        slots: u32,
        slot_bytes: u32,
    },
    /// A preview in `slot`: BGRA, `width` x `height`, rows packed.
    Frame {
        slot: u32,
        width: u32,
        height: u32,
        sequence: u64,
    },
    /// Photo `shot`'s burst is in: it is being developed.
    Captured(u32),
    /// Photo `shot` is written.
    Saved(u32),
    /// Photo `shot` failed, or, for 0, the camera did: it is closed.
    Failed(u32, String),
    /// Live exposure, white balance, focus, lock, and flash telemetry.
    Telemetry(Telemetry),
}

/// The most descriptors beside one message.
pub const MAX_FDS: usize = 4;
const MAX_MESSAGE: usize = 4096;

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, rest) = self.0.split_at_checked(N)?;
        self.0 = rest;
        head.try_into().ok()
    }
    fn u8(&mut self) -> Option<u8> {
        self.take::<1>().map(|b| b[0])
    }
    fn bool(&mut self) -> Option<bool> {
        self.u8().map(|b| b != 0)
    }
    fn u16(&mut self) -> Option<u16> {
        self.take().map(u16::from_le_bytes)
    }
    fn u32(&mut self) -> Option<u32> {
        self.take().map(u32::from_le_bytes)
    }
    fn u64(&mut self) -> Option<u64> {
        self.take().map(u64::from_le_bytes)
    }
    fn i64(&mut self) -> Option<i64> {
        self.take().map(i64::from_le_bytes)
    }
    fn f32(&mut self) -> Option<f32> {
        self.take().map(f32::from_le_bytes)
    }
    fn f64(&mut self) -> Option<f64> {
        self.take().map(f64::from_le_bytes)
    }
    fn rest(&mut self) -> String {
        String::from_utf8_lossy(std::mem::take(&mut self.0)).into_owned()
    }
}

impl Request {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Request::Open(id) => {
                out.push(1);
                out.extend_from_slice(id.as_bytes());
            }
            Request::Close => out.push(2),
            Request::Focus(x, y) => {
                out.push(3);
                out.extend_from_slice(&x.to_le_bytes());
                out.extend_from_slice(&y.to_le_bytes());
            }
            Request::Zoom(zoom) => {
                out.push(4);
                out.extend_from_slice(&zoom.to_le_bytes());
            }
            Request::Shoot(shot, size) => {
                out.push(5);
                out.extend_from_slice(&shot.to_le_bytes());
                if let Some((width, height)) = size {
                    out.extend_from_slice(&width.to_le_bytes());
                    out.extend_from_slice(&height.to_le_bytes());
                }
            }
            Request::Release(slot) => {
                out.push(6);
                out.extend_from_slice(&slot.to_le_bytes());
            }
            Request::SetEv(ev) => {
                out.push(7);
                out.extend_from_slice(&ev.to_le_bytes());
            }
            Request::Meter(point) => {
                out.push(8);
                match point {
                    None => out.push(0),
                    Some((x, y)) => {
                        out.push(1);
                        out.extend_from_slice(&x.to_le_bytes());
                        out.extend_from_slice(&y.to_le_bytes());
                    }
                }
            }
            Request::SetLocks { ae, af, awb } => {
                out.push(9);
                out.push(*ae as u8);
                out.push(*af as u8);
                out.push(*awb as u8);
            }
            Request::SetManualExposure { exposure_us, gain } => {
                out.push(10);
                match exposure_us {
                    None => out.push(0),
                    Some(us) => {
                        out.push(1);
                        out.extend_from_slice(&us.to_le_bytes());
                    }
                }
                match gain {
                    None => out.push(0),
                    Some(g) => {
                        out.push(1);
                        out.extend_from_slice(&g.to_le_bytes());
                    }
                }
            }
            Request::SetWhiteBalance(mode) => {
                out.push(11);
                match mode {
                    WbMode::Auto => out.push(0),
                    WbMode::Daylight => out.push(1),
                    WbMode::Cloudy => out.push(2),
                    WbMode::Shade => out.push(3),
                    WbMode::Tungsten => out.push(4),
                    WbMode::Fluorescent => out.push(5),
                    WbMode::Kelvin(k) => {
                        out.push(6);
                        out.extend_from_slice(&k.to_le_bytes());
                    }
                }
            }
            Request::SetFocusMode(mode) => {
                out.push(12);
                match mode {
                    FocusMode::Auto => out.push(0),
                    FocusMode::Continuous => out.push(1),
                    FocusMode::Macro => out.push(2),
                    FocusMode::Infinity => out.push(3),
                    FocusMode::Manual(pos) => {
                        out.push(4);
                        out.extend_from_slice(&pos.to_le_bytes());
                    }
                }
            }
            Request::SetCapture(config) => {
                out.push(13);
                out.push(match config.mode {
                    CaptureMode::Hdr => 0,
                    CaptureMode::Fast => 1,
                    CaptureMode::Night => 2,
                    CaptureMode::Dro => 3,
                });
                out.push(config.jpeg_quality);
                out.push(config.mirror_photo as u8);
                out.push(match config.flash {
                    FlashMode::Off => 0,
                    FlashMode::Auto => 1,
                    FlashMode::On => 2,
                    FlashMode::Torch => 3,
                });
                match config.gps {
                    None => out.push(0),
                    Some(gps) => {
                        out.push(1);
                        out.extend_from_slice(&gps.latitude.to_le_bytes());
                        out.extend_from_slice(&gps.longitude.to_le_bytes());
                        match gps.altitude {
                            None => out.push(0),
                            Some(alt) => {
                                out.push(1);
                                out.extend_from_slice(&alt.to_le_bytes());
                            }
                        }
                        out.extend_from_slice(&gps.timestamp.to_le_bytes());
                    }
                }
                out.push(config.brighten_low_light as u8);
                out.push(match config.npu_denoise {
                    NpuDenoise::Off => 0,
                    NpuDenoise::LowLight => 1,
                    NpuDenoise::On => 2,
                });
            }
            Request::SetOrientation(mode) => {
                out.push(14);
                match mode {
                    OrientationMode::Device => out.push(0),
                    OrientationMode::FixedPreview { device_turn } => {
                        out.push(1);
                        let turn = OrientationMode::normalize_turn(*device_turn);
                        out.extend_from_slice(&turn.to_le_bytes());
                    }
                }
            }
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let (&kind, rest) = bytes.split_first()?;
        let mut reader = Reader(rest);
        Some(match kind {
            1 => Request::Open(reader.rest()),
            2 => Request::Close,
            3 => Request::Focus(reader.f32()?, reader.f32()?),
            4 => Request::Zoom(reader.f32()?),
            5 => {
                let shot = reader.u32()?;
                let size = reader.u32().zip(reader.u32());
                Request::Shoot(
                    shot,
                    size.filter(|&(width, height)| width > 0 && height > 0),
                )
            }
            6 => Request::Release(reader.u32()?),
            7 => Request::SetEv(reader.f32()?),
            8 => {
                let present = reader.u8()?;
                let point = match present {
                    0 => None,
                    1 => Some((reader.f32()?, reader.f32()?)),
                    _ => return None,
                };
                Request::Meter(point)
            }
            9 => Request::SetLocks {
                ae: reader.bool()?,
                af: reader.bool()?,
                awb: reader.bool()?,
            },
            10 => {
                let exposure_us = match reader.u8()? {
                    0 => None,
                    1 => Some(reader.u32()?),
                    _ => return None,
                };
                let gain = match reader.u8()? {
                    0 => None,
                    1 => Some(reader.f32()?),
                    _ => return None,
                };
                Request::SetManualExposure { exposure_us, gain }
            }
            11 => {
                let mode = match reader.u8()? {
                    0 => WbMode::Auto,
                    1 => WbMode::Daylight,
                    2 => WbMode::Cloudy,
                    3 => WbMode::Shade,
                    4 => WbMode::Tungsten,
                    5 => WbMode::Fluorescent,
                    6 => WbMode::Kelvin(reader.u32()?),
                    _ => return None,
                };
                Request::SetWhiteBalance(mode)
            }
            12 => {
                let mode = match reader.u8()? {
                    0 => FocusMode::Auto,
                    1 => FocusMode::Continuous,
                    2 => FocusMode::Macro,
                    3 => FocusMode::Infinity,
                    4 => FocusMode::Manual(reader.f32()?),
                    _ => return None,
                };
                Request::SetFocusMode(mode)
            }
            13 => {
                let mode = match reader.u8()? {
                    0 => CaptureMode::Hdr,
                    1 => CaptureMode::Fast,
                    2 => CaptureMode::Night,
                    3 => CaptureMode::Dro,
                    _ => return None,
                };
                let jpeg_quality = reader.u8()?;
                let mirror_photo = reader.bool()?;
                let flash = match reader.u8()? {
                    0 => FlashMode::Off,
                    1 => FlashMode::Auto,
                    2 => FlashMode::On,
                    3 => FlashMode::Torch,
                    _ => return None,
                };
                let gps = match reader.u8()? {
                    0 => None,
                    1 => {
                        let latitude = reader.f64()?;
                        let longitude = reader.f64()?;
                        let altitude = match reader.u8()? {
                            0 => None,
                            1 => Some(reader.f64()?),
                            _ => return None,
                        };
                        let timestamp = reader.i64()?;
                        Some(GpsTag {
                            latitude,
                            longitude,
                            altitude,
                            timestamp,
                        })
                    }
                    _ => return None,
                };
                let brighten_low_light = reader.bool().unwrap_or(false);
                let npu_denoise = match reader.u8().unwrap_or(0) {
                    0 => NpuDenoise::Off,
                    1 => NpuDenoise::LowLight,
                    2 => NpuDenoise::On,
                    _ => return None,
                };
                Request::SetCapture(CaptureConfig {
                    mode,
                    jpeg_quality,
                    mirror_photo,
                    flash,
                    gps,
                    brighten_low_light,
                    npu_denoise,
                })
            }
            14 => {
                let mode = match reader.u8()? {
                    0 => OrientationMode::Device,
                    1 => OrientationMode::FixedPreview {
                        device_turn: OrientationMode::normalize_turn(reader.u16()?),
                    },
                    _ => return None,
                };
                Request::SetOrientation(mode)
            }
            _ => return None,
        })
    }
}

impl Reply {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Reply::Opened {
                width,
                height,
                lens,
                slots,
                slot_bytes,
            } => {
                out.push(1);
                out.extend_from_slice(&width.to_le_bytes());
                out.extend_from_slice(&height.to_le_bytes());
                out.push(*lens as u8);
                out.extend_from_slice(&slots.to_le_bytes());
                out.extend_from_slice(&slot_bytes.to_le_bytes());
            }
            Reply::Frame {
                slot,
                width,
                height,
                sequence,
            } => {
                out.push(2);
                out.extend_from_slice(&slot.to_le_bytes());
                out.extend_from_slice(&width.to_le_bytes());
                out.extend_from_slice(&height.to_le_bytes());
                out.extend_from_slice(&sequence.to_le_bytes());
            }
            Reply::Captured(shot) => {
                out.push(3);
                out.extend_from_slice(&shot.to_le_bytes());
            }
            Reply::Saved(shot) => {
                out.push(4);
                out.extend_from_slice(&shot.to_le_bytes());
            }
            Reply::Failed(shot, text) => {
                out.push(5);
                out.extend_from_slice(&shot.to_le_bytes());
                // A message is one packet: keep the text within it.
                let mut end = text.len().min(MAX_MESSAGE - 8);
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                out.extend_from_slice(&text.as_bytes()[..end]);
            }
            Reply::Telemetry(t) => {
                out.push(6);
                out.extend_from_slice(&t.exposure_us.to_le_bytes());
                out.extend_from_slice(&t.gain.to_le_bytes());
                out.extend_from_slice(&t.digital_gain.to_le_bytes());
                out.extend_from_slice(&t.wb_kelvin.to_le_bytes());
                out.extend_from_slice(&t.focus_pos.to_le_bytes());
                out.push(t.focusing as u8);
                out.push(t.ae_locked as u8);
                out.push(t.af_locked as u8);
                out.push(t.awb_locked as u8);
                out.extend_from_slice(&t.ev.to_le_bytes());
                out.extend_from_slice(&t.min_exposure_us.to_le_bytes());
                out.extend_from_slice(&t.max_exposure_us.to_le_bytes());
                out.extend_from_slice(&t.max_gain.to_le_bytes());
                out.push(t.has_flash as u8);
                out.push(t.low_light as u8);
            }
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let (&kind, rest) = bytes.split_first()?;
        let mut reader = Reader(rest);
        Some(match kind {
            1 => Reply::Opened {
                width: reader.u32()?,
                height: reader.u32()?,
                lens: reader.bool()?,
                slots: reader.u32()?,
                slot_bytes: reader.u32()?,
            },
            2 => Reply::Frame {
                slot: reader.u32()?,
                width: reader.u32()?,
                height: reader.u32()?,
                sequence: reader.u64()?,
            },
            3 => Reply::Captured(reader.u32()?),
            4 => Reply::Saved(reader.u32()?),
            5 => Reply::Failed(reader.u32()?, reader.rest()),
            6 => Reply::Telemetry(Telemetry {
                exposure_us: reader.u32()?,
                gain: reader.f32()?,
                digital_gain: reader.f32()?,
                wb_kelvin: reader.u32()?,
                focus_pos: reader.f32()?,
                focusing: reader.bool()?,
                ae_locked: reader.bool()?,
                af_locked: reader.bool()?,
                awb_locked: reader.bool()?,
                ev: reader.f32()?,
                min_exposure_us: reader.u32()?,
                max_exposure_us: reader.u32()?,
                max_gain: reader.f32()?,
                has_flash: reader.bool()?,
                low_light: reader.bool()?,
            }),
            _ => return None,
        })
    }
}

/// A connected pair of session sockets.
pub fn pair() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    // SAFETY: socketpair fills both descriptors on success.
    if unsafe {
        libc::socketpair(
            libc::AF_UNIX,
            libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
            0,
            fds.as_mut_ptr(),
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both are new descriptors this process owns.
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

/// Room for `MAX_FDS` descriptors of ancillary data, aligned for cmsghdr.
#[repr(C, align(8))]
struct Control([u8; 64]);

/// Sends one message with `fds` beside it.
pub fn send(socket: BorrowedFd<'_>, bytes: &[u8], fds: &[BorrowedFd<'_>]) -> io::Result<()> {
    assert!(fds.len() <= MAX_FDS);
    let mut iov = libc::iovec {
        iov_base: bytes.as_ptr() as *mut libc::c_void,
        iov_len: bytes.len(),
    };
    let mut control = Control([0; 64]);
    // SAFETY: an all-zero msghdr is valid; the pointers set below outlive
    // the call.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    if !fds.is_empty() {
        let size = std::mem::size_of_val(fds) as u32;
        // SAFETY: the control buffer holds one header and `MAX_FDS` fds.
        unsafe {
            message.msg_control = control.0.as_mut_ptr().cast();
            message.msg_controllen = libc::CMSG_SPACE(size) as _;
            let header = libc::CMSG_FIRSTHDR(&message);
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len = libc::CMSG_LEN(size) as _;
            let data = libc::CMSG_DATA(header).cast::<RawFd>();
            for (index, fd) in fds.iter().enumerate() {
                data.add(index).write_unaligned(fd.as_raw_fd());
            }
        }
    }
    loop {
        // SAFETY: `message` describes valid buffers.
        let sent = unsafe { libc::sendmsg(socket.as_raw_fd(), &message, libc::MSG_NOSIGNAL) };
        if sent >= 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// Takes the next message and the descriptors beside it. Without `wait`,
/// `None` when no message is there. The peer leaving is `UnexpectedEof`.
pub fn recv(socket: BorrowedFd<'_>, wait: bool) -> io::Result<Option<(Vec<u8>, Vec<OwnedFd>)>> {
    let mut bytes = vec![0u8; MAX_MESSAGE];
    let mut iov = libc::iovec {
        iov_base: bytes.as_mut_ptr().cast(),
        iov_len: bytes.len(),
    };
    let mut control = Control([0; 64]);
    // SAFETY: an all-zero msghdr is valid; the pointers set below outlive
    // the call.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    message.msg_control = control.0.as_mut_ptr().cast();
    message.msg_controllen = control.0.len() as _;
    let flags = libc::MSG_CMSG_CLOEXEC | if wait { 0 } else { libc::MSG_DONTWAIT };
    let length = loop {
        // SAFETY: `message` describes valid buffers.
        let length = unsafe { libc::recvmsg(socket.as_raw_fd(), &mut message, flags) };
        if length >= 0 {
            break length as usize;
        }
        let error = io::Error::last_os_error();
        match error.kind() {
            io::ErrorKind::Interrupted => continue,
            io::ErrorKind::WouldBlock if !wait => return Ok(None),
            _ => return Err(error),
        }
    };
    let mut fds = Vec::new();
    // SAFETY: walks the control messages recvmsg wrote.
    unsafe {
        let mut header = libc::CMSG_FIRSTHDR(&message);
        while !header.is_null() {
            if (*header).cmsg_level == libc::SOL_SOCKET && (*header).cmsg_type == libc::SCM_RIGHTS {
                let data = libc::CMSG_DATA(header).cast::<RawFd>();
                let count =
                    ((*header).cmsg_len as usize - libc::CMSG_LEN(0) as usize) / size_of::<RawFd>();
                for index in 0..count {
                    fds.push(OwnedFd::from_raw_fd(data.add(index).read_unaligned()));
                }
            }
            header = libc::CMSG_NXTHDR(&message, header);
        }
    }
    if length == 0 && fds.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "the other side left",
        ));
    }
    bytes.truncate(length);
    Ok(Some((bytes, fds)))
}

/// Memory shared between braun and its client: the preview slots.
pub struct Shared {
    data: *mut u8,
    length: usize,
    fd: OwnedFd,
}

// The memory is plain bytes; who writes where is the protocol's business.
unsafe impl Send for Shared {}

impl Shared {
    /// New memory of `length` bytes, to write.
    pub fn create(length: usize) -> io::Result<Self> {
        // SAFETY: the name is a C string; the flags are memfd's own.
        let raw = unsafe {
            libc::memfd_create(
                c"braun-preview".as_ptr(),
                libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
            )
        };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a new descriptor this process owns.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        // SAFETY: sizes the memfd this process owns.
        if unsafe { libc::ftruncate(fd.as_raw_fd(), length as libc::off_t) } < 0 {
            return Err(io::Error::last_os_error());
        }
        // The client can neither shrink nor grow it under braun.
        // SAFETY: seals the memfd this process owns.
        unsafe {
            libc::fcntl(
                fd.as_raw_fd(),
                libc::F_ADD_SEALS,
                libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL,
            )
        };
        Self::map(fd, length, libc::PROT_READ | libc::PROT_WRITE)
    }

    /// The client's view of memory braun shared, `length` bytes, to read.
    pub fn open(fd: OwnedFd, length: usize) -> io::Result<Self> {
        Self::map(fd, length, libc::PROT_READ)
    }

    fn map(fd: OwnedFd, length: usize, protection: i32) -> io::Result<Self> {
        // SAFETY: maps `length` bytes of the memfd.
        let data = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                length,
                protection,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if data == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            data: data.cast(),
            length,
            fd,
        })
    }

    pub fn fd(&self) -> BorrowedFd<'_> {
        use std::os::fd::AsFd;
        self.fd.as_fd()
    }

    /// `length` bytes from `offset`, if the memory has them.
    pub fn read(&self, offset: usize, length: usize) -> Option<&[u8]> {
        (offset.checked_add(length)? <= self.length)
            // SAFETY: within the mapping.
            .then(|| unsafe { std::slice::from_raw_parts(self.data.add(offset), length) })
    }

    /// Writes `bytes` at `offset`, if they fit.
    pub fn write(&mut self, offset: usize, bytes: &[u8]) -> bool {
        let fits = offset
            .checked_add(bytes.len())
            .is_some_and(|end| end <= self.length);
        if fits {
            // SAFETY: within the mapping, which braun maps writable.
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.data.add(offset), bytes.len())
            };
        }
        fits
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        // SAFETY: mapped by `map` with this length.
        unsafe { libc::munmap(self.data.cast(), self.length) };
    }
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsFd;

    use super::{
        CaptureConfig, CaptureMode, FlashMode, FocusMode, GpsTag, NpuDenoise, OrientationMode,
        Reply, Request, Shared, Telemetry, WbMode, pair, recv, send,
    };

    #[test]
    fn messages_round_trip() {
        for request in [
            Request::Open("ov50e40".into()),
            Request::Close,
            Request::Focus(0.25, 0.75),
            Request::Zoom(2.0),
            Request::Shoot(7, None),
            Request::Shoot(8, Some((1440, 1080))),
            Request::Release(2),
            Request::SetEv(-2.5),
            Request::SetEv(1.75),
            Request::Meter(None),
            Request::Meter(Some((0.35, 0.65))),
            Request::SetLocks {
                ae: true,
                af: false,
                awb: true,
            },
            Request::SetLocks {
                ae: false,
                af: true,
                awb: false,
            },
            Request::SetManualExposure {
                exposure_us: None,
                gain: None,
            },
            Request::SetManualExposure {
                exposure_us: Some(8333),
                gain: None,
            },
            Request::SetManualExposure {
                exposure_us: None,
                gain: Some(4.5),
            },
            Request::SetManualExposure {
                exposure_us: Some(16_666),
                gain: Some(2.0),
            },
            Request::SetWhiteBalance(WbMode::Auto),
            Request::SetWhiteBalance(WbMode::Daylight),
            Request::SetWhiteBalance(WbMode::Cloudy),
            Request::SetWhiteBalance(WbMode::Shade),
            Request::SetWhiteBalance(WbMode::Tungsten),
            Request::SetWhiteBalance(WbMode::Fluorescent),
            Request::SetWhiteBalance(WbMode::Kelvin(4800)),
            Request::SetFocusMode(FocusMode::Auto),
            Request::SetFocusMode(FocusMode::Continuous),
            Request::SetFocusMode(FocusMode::Macro),
            Request::SetFocusMode(FocusMode::Infinity),
            Request::SetFocusMode(FocusMode::Manual(0.42)),
            Request::SetCapture(CaptureConfig::default()),
            Request::SetCapture(CaptureConfig {
                mode: CaptureMode::Fast,
                jpeg_quality: 85,
                mirror_photo: true,
                flash: FlashMode::Auto,
                gps: Some(GpsTag {
                    latitude: 37.7749,
                    longitude: -122.4194,
                    altitude: None,
                    timestamp: 1_760_000_000,
                }),
                brighten_low_light: false,
                npu_denoise: NpuDenoise::Off,
            }),
            Request::SetCapture(CaptureConfig {
                mode: CaptureMode::Night,
                jpeg_quality: 98,
                mirror_photo: false,
                flash: FlashMode::On,
                gps: Some(GpsTag {
                    latitude: -33.8688,
                    longitude: 151.2093,
                    altitude: Some(42.5),
                    timestamp: 1_760_000_123,
                }),
                brighten_low_light: true,
                npu_denoise: NpuDenoise::LowLight,
            }),
            Request::SetCapture(CaptureConfig {
                mode: CaptureMode::Dro,
                jpeg_quality: 75,
                mirror_photo: false,
                flash: FlashMode::Torch,
                gps: None,
                brighten_low_light: true,
                npu_denoise: NpuDenoise::On,
            }),
            Request::SetOrientation(OrientationMode::Device),
            Request::SetOrientation(OrientationMode::FixedPreview { device_turn: 0 }),
            Request::SetOrientation(OrientationMode::FixedPreview { device_turn: 90 }),
            Request::SetOrientation(OrientationMode::FixedPreview { device_turn: 180 }),
            Request::SetOrientation(OrientationMode::FixedPreview { device_turn: 270 }),
        ] {
            assert_eq!(Request::decode(&request.encode()), Some(request));
        }
        for reply in [
            Reply::Opened {
                width: 3072,
                height: 4096,
                lens: true,
                slots: 3,
                slot_bytes: 3 << 20,
            },
            Reply::Frame {
                slot: 1,
                width: 768,
                height: 1024,
                sequence: 1 << 40,
            },
            Reply::Captured(3),
            Reply::Saved(3),
            Reply::Failed(0, "OV50E40: no frame from the sensor".into()),
            Reply::Telemetry(Telemetry {
                exposure_us: 12_500,
                gain: 2.25,
                digital_gain: 1.0,
                wb_kelvin: 5200,
                focus_pos: 0.35,
                focusing: true,
                ae_locked: true,
                af_locked: false,
                awb_locked: true,
                ev: -0.5,
                min_exposure_us: 100,
                max_exposure_us: 100_000,
                max_gain: 16.0,
                has_flash: true,
                low_light: false,
            }),
        ] {
            assert_eq!(Reply::decode(&reply.encode()), Some(reply));
        }
        // Reject truncated / invalid enum discriminants.
        assert_eq!(Request::decode(&[7]), None);
        assert_eq!(Request::decode(&[8, 2]), None);
        assert_eq!(Request::decode(&[11, 9]), None);
        assert_eq!(Request::decode(&[12, 9]), None);
        assert_eq!(Request::decode(&[13, 9, 92, 0, 0, 0]), None);
        // Legacy SetCapture without trailing brighten_low_light / npu_denoise bytes.
        assert_eq!(
            Request::decode(&[13, 2, 92, 0, 0, 0]),
            Some(Request::SetCapture(CaptureConfig {
                mode: CaptureMode::Night,
                brighten_low_light: false,
                npu_denoise: NpuDenoise::Off,
                ..CaptureConfig::default()
            }))
        );
        assert_eq!(
            Request::decode(&[13, 2, 92, 0, 0, 0, 1]),
            Some(Request::SetCapture(CaptureConfig {
                mode: CaptureMode::Night,
                brighten_low_light: true,
                npu_denoise: NpuDenoise::Off,
                ..CaptureConfig::default()
            }))
        );
        assert_eq!(Request::decode(&[13, 2, 92, 0, 0, 0, 1, 9]), None);
        assert_eq!(Request::decode(&[14, 9]), None);
        assert_eq!(Request::decode(&[14, 1, 0]), None);
        assert_eq!(Reply::decode(&[6, 0, 0]), None);
    }

    #[test]
    fn descriptors_travel_with_messages() {
        let (a, b) = pair().unwrap();
        let mut shared = Shared::create(4096).unwrap();
        assert!(shared.write(10, b"frame"));
        assert!(!shared.write(4094, b"frame"));
        send(a.as_fd(), &Request::Shoot(1, None).encode(), &[shared.fd()]).unwrap();
        let (bytes, fds) = recv(b.as_fd(), true).unwrap().unwrap();
        assert_eq!(Request::decode(&bytes), Some(Request::Shoot(1, None)));
        let view = Shared::open(fds.into_iter().next().unwrap(), 4096).unwrap();
        assert_eq!(view.read(10, 5), Some(&b"frame"[..]));
        // Verify MAX_FDS (4) descriptors travel in a single packet.
        let s2 = Shared::create(64).unwrap();
        let s3 = Shared::create(64).unwrap();
        let s4 = Shared::create(64).unwrap();
        send(
            a.as_fd(),
            &Request::Shoot(2, None).encode(),
            &[shared.fd(), s2.fd(), s3.fd(), s4.fd()],
        )
        .unwrap();
        let (bytes, fds) = recv(b.as_fd(), true).unwrap().unwrap();
        assert_eq!(Request::decode(&bytes), Some(Request::Shoot(2, None)));
        assert_eq!(fds.len(), 4);
        assert!(recv(b.as_fd(), false).unwrap().is_none());
        drop(a);
        assert!(recv(b.as_fd(), true).is_err());
    }
}
