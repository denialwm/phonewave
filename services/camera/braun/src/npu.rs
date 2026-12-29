//! Optional Hexagon NPU neural image denoising via Phonewave's `npud` daemon.
//!
//! Connects lazily to `@denial-npud` over an abstract `AF_UNIX` stream socket,
//! opens a 1-slot `NPUD_OP_INIT_DENOISE` (`NAFNet-SIDD-width32` FP16) session
//! with zero-copy DMA-BUF tensors and a shared-memory futex doorbell, and runs
//! overlapping 512x512 tiles with smooth C1 raised-cosine feathering so tile
//! seams are invisible.
//!
//! Sessions are reused across consecutive photos while a camera client is open
//! (zero graph-reload latency) and dropped automatically once the last camera
//! session closes so `npud` frees its QNN context memory immediately.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const NPUD_SOCK_NAME: &[u8] = b"denial-npud";
const NPUD_OP_INIT_DENOISE: u32 = 6;

/// Fixed tile width and height for `NAFNet-SIDD-width32` on Hexagon HTP.
pub const TILE_SIZE: usize = 512;
/// Overlap between adjacent tiles in pixels (raised-cosine feathered).
pub const TILE_OVERLAP: usize = 64;
/// Nominal stride between adjacent tile origins.
pub const TILE_STRIDE: usize = TILE_SIZE - TILE_OVERLAP;

const DMA_BUF_IOCTL_SYNC: libc::c_ulong = 0x4008_6200;
const DMA_BUF_SYNC_READ: u64 = 1 << 0;
const DMA_BUF_SYNC_WRITE: u64 = 1 << 1;
const DMA_BUF_SYNC_START: u64 = 0 << 2;
const DMA_BUF_SYNC_END: u64 = 1 << 2;

const INIT_TIMEOUT_SECS: i64 = 120;
const TILE_TIMEOUT: Duration = Duration::from_secs(15);

#[repr(C)]
struct NpudReq {
    op: u32,
    flags: u32,
    tw: u32,
    th: u32,
}

#[repr(C)]
#[derive(Default)]
struct NpudRsp {
    status: i32,
    version: u32,
    tensor_bytes: u64,
    head_bytes: u64,
    alloc_tensor: u64,
    alloc_head: u64,
    time_ns: u64,
}

#[repr(C)]
struct NpudDoorbell {
    req_seq: AtomicU32,
    rsp_seq: AtomicU32,
    slot: AtomicU32,
    stop: AtomicU32,
    status: i32,
    daemon_sleeping: AtomicU32,
    client_sleeping: AtomicU32,
    reserved: u32,
    time_ns: u64,
}

#[repr(C)]
struct DmaBufSync {
    flags: u64,
}

#[repr(C, align(8))]
struct Control([u8; 64]);

struct NpuSession {
    sock: OwnedFd,
    in_fd: OwnedFd,
    out_fd: OwnedFd,
    _db_fd: OwnedFd,
    in_map: *mut u16,
    out_map: *const u16,
    db: *mut NpudDoorbell,
    alloc_in: usize,
    alloc_out: usize,
    seq: u32,
}

// SAFETY: `NpuSession` owns its socket, DMA-BUF fds, and mmap regions exclusively
// and is only accessed while holding `SESSION`'s `Mutex`.
unsafe impl Send for NpuSession {}

impl Drop for NpuSession {
    fn drop(&mut self) {
        // Signal the daemon's doorbell thread to exit cleanly.
        // SAFETY: `self.db` points to a valid 4096-byte shared mapping until munmap.
        unsafe {
            let db = &*self.db;
            db.stop.store(1, Ordering::Release);
            db.req_seq.fetch_add(1, Ordering::Release);
            libc::syscall(
                libc::SYS_futex,
                &db.req_seq as *const AtomicU32,
                libc::FUTEX_WAKE,
                1i32,
                std::ptr::null::<libc::timespec>(),
                std::ptr::null::<u32>(),
                0u32,
            );
            libc::munmap(self.db.cast(), 4096);
            libc::munmap(self.in_map.cast(), self.alloc_in);
            libc::munmap(self.out_map.cast_mut().cast(), self.alloc_out);
        }
    }
}

static SESSION: Mutex<Option<NpuSession>> = Mutex::new(None);
static ACTIVE_CAMERA_SESSIONS: AtomicUsize = AtomicUsize::new(0);

/// Keeps any cached `npud` denoise session alive while a camera client is open
/// and releases it once the last camera session closes.
pub struct SessionGuard;

impl SessionGuard {
    pub fn new() -> Self {
        ACTIVE_CAMERA_SESSIONS.fetch_add(1, Ordering::AcqRel);
        Self
    }
}

impl Default for SessionGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        if ACTIVE_CAMERA_SESSIONS.fetch_sub(1, Ordering::AcqRel) == 1
            && let Ok(mut guard) = SESSION.try_lock()
        {
            *guard = None;
        }
    }
}

fn connect_npud(timeout_secs: i64) -> io::Result<OwnedFd> {
    // SAFETY: standard socket creation with SOCK_CLOEXEC.
    let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is a fresh socket descriptor owned by us.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };

    let tv = libc::timeval {
        tv_sec: timeout_secs,
        tv_usec: 0,
    };
    // SAFETY: valid timeval pointer and size for SO_RCVTIMEO / SO_SNDTIMEO.
    unsafe {
        libc::setsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            (&tv as *const libc::timeval).cast(),
            size_of::<libc::timeval>() as libc::socklen_t,
        );
        libc::setsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_SNDTIMEO,
            (&tv as *const libc::timeval).cast(),
            size_of::<libc::timeval>() as libc::socklen_t,
        );
    }

    // SAFETY: all-zero sockaddr_un is valid; abstract name starts with NUL at index 0.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    unsafe {
        std::ptr::copy_nonoverlapping(
            NPUD_SOCK_NAME.as_ptr(),
            addr.sun_path.as_mut_ptr().cast::<u8>().add(1),
            NPUD_SOCK_NAME.len(),
        );
    }
    let alen = (std::mem::offset_of!(libc::sockaddr_un, sun_path) + 1 + NPUD_SOCK_NAME.len())
        as libc::socklen_t;
    // SAFETY: `addr` is initialized for `alen` bytes.
    if unsafe {
        libc::connect(
            fd.as_raw_fd(),
            (&addr as *const libc::sockaddr_un).cast(),
            alen,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

fn write_all_sock(fd: RawFd, mut buf: &[u8]) -> io::Result<()> {
    while !buf.is_empty() {
        // SAFETY: `buf` is a valid readable byte slice.
        let n = unsafe { libc::send(fd, buf.as_ptr().cast(), buf.len(), libc::MSG_NOSIGNAL) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        buf = &buf[n as usize..];
    }
    Ok(())
}

fn read_exact_sock(fd: RawFd, mut buf: &mut [u8]) -> io::Result<()> {
    while !buf.is_empty() {
        // SAFETY: `buf` is a valid writable byte slice.
        let n = unsafe { libc::recv(fd, buf.as_mut_ptr().cast(), buf.len(), 0) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "npud closed connection",
            ));
        }
        buf = &mut buf[n as usize..];
    }
    Ok(())
}

fn recv_rsp_fds(fd: RawFd) -> io::Result<(NpudRsp, Vec<OwnedFd>)> {
    let mut rsp = NpudRsp::default();
    let rsp_len = size_of::<NpudRsp>();
    let mut iov = libc::iovec {
        iov_base: (&mut rsp as *mut NpudRsp).cast(),
        iov_len: rsp_len,
    };
    let mut control = Control([0u8; 64]);
    // SAFETY: all-zero msghdr is valid; pointers outlive recvmsg.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.0.as_mut_ptr().cast();
    msg.msg_controllen = control.0.len() as _;

    let got = loop {
        // SAFETY: `msg` describes valid buffers.
        let n = unsafe { libc::recvmsg(fd, &mut msg, libc::MSG_CMSG_CLOEXEC) };
        if n >= 0 {
            break n as usize;
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    };
    if got == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "npud closed connection",
        ));
    }

    let mut fds = Vec::new();
    // SAFETY: walks ancillary control messages populated by recvmsg.
    unsafe {
        let mut cm = libc::CMSG_FIRSTHDR(&msg);
        while !cm.is_null() {
            if (*cm).cmsg_level == libc::SOL_SOCKET && (*cm).cmsg_type == libc::SCM_RIGHTS {
                let data = libc::CMSG_DATA(cm).cast::<RawFd>();
                let count =
                    ((*cm).cmsg_len as usize - libc::CMSG_LEN(0) as usize) / size_of::<RawFd>();
                for i in 0..count {
                    fds.push(OwnedFd::from_raw_fd(data.add(i).read_unaligned()));
                }
            }
            cm = libc::CMSG_NXTHDR(&msg, cm);
        }
    }

    if got < rsp_len {
        // SAFETY: `rsp` is plain-old-data bytes; fill remaining trailing bytes.
        let tail = unsafe {
            std::slice::from_raw_parts_mut(
                (&mut rsp as *mut NpudRsp).cast::<u8>().add(got),
                rsp_len - got,
            )
        };
        read_exact_sock(fd, tail)?;
    }

    Ok((rsp, fds))
}

fn dma_sync(fd: RawFd, flags: u64) {
    let sync = DmaBufSync { flags };
    // SAFETY: valid DMA_BUF_IOCTL_SYNC call on a dma-buf fd.
    unsafe {
        libc::ioctl(fd, DMA_BUF_IOCTL_SYNC, &sync);
    }
}

fn sock_peer_gone(fd: RawFd) -> bool {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: valid pollfd pointer for 1 fd with 0 ms timeout.
    let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
    rc > 0 && (pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLIN)) != 0
}

impl NpuSession {
    fn open() -> Result<Self, String> {
        let sock =
            connect_npud(INIT_TIMEOUT_SECS).map_err(|e| format!("connect @denial-npud: {e}"))?;
        let req = NpudReq {
            op: NPUD_OP_INIT_DENOISE,
            flags: 0,
            tw: TILE_SIZE as u32,
            th: TILE_SIZE as u32,
        };
        // SAFETY: `NpudReq` is a #[repr(C)] plain integer struct with no padding.
        let req_bytes = unsafe {
            std::slice::from_raw_parts((&req as *const NpudReq).cast::<u8>(), size_of::<NpudReq>())
        };
        write_all_sock(sock.as_raw_fd(), req_bytes)
            .map_err(|e| format!("send INIT_DENOISE: {e}"))?;
        let (rsp, mut fds) =
            recv_rsp_fds(sock.as_raw_fd()).map_err(|e| format!("recv INIT_DENOISE: {e}"))?;
        if rsp.status != 0 {
            return Err(format!(
                "npud INIT_DENOISE {}x{} failed (errno {})",
                TILE_SIZE, TILE_SIZE, -rsp.status
            ));
        }
        if fds.len() != 3 {
            return Err(format!(
                "npud INIT_DENOISE returned {} fds (expected 3)",
                fds.len()
            ));
        }
        let expected_bytes = (TILE_SIZE * TILE_SIZE * 3 * 2) as u64;
        if rsp.tensor_bytes != expected_bytes || rsp.head_bytes != expected_bytes {
            return Err(format!(
                "npud tensor size mismatch: in={} out={} expected={}",
                rsp.tensor_bytes, rsp.head_bytes, expected_bytes
            ));
        }
        let alloc_in = rsp.alloc_tensor as usize;
        let alloc_out = rsp.alloc_head as usize;
        if alloc_in < expected_bytes as usize || alloc_out < expected_bytes as usize {
            return Err("npud dma-buf allocation smaller than tensor".into());
        }

        let db_fd = fds.pop().unwrap();
        let out_fd = fds.pop().unwrap();
        let in_fd = fds.pop().unwrap();

        // SAFETY: mapping valid dma-bufs and 4096-byte shared doorbell memfd.
        let in_ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                alloc_in,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                in_fd.as_raw_fd(),
                0,
            )
        };
        if in_ptr == libc::MAP_FAILED {
            return Err(format!("mmap in_fd: {}", io::Error::last_os_error()));
        }
        let out_ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                alloc_out,
                libc::PROT_READ,
                libc::MAP_SHARED,
                out_fd.as_raw_fd(),
                0,
            )
        };
        if out_ptr == libc::MAP_FAILED {
            unsafe { libc::munmap(in_ptr, alloc_in) };
            return Err(format!("mmap out_fd: {}", io::Error::last_os_error()));
        }
        let db_ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                4096,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                db_fd.as_raw_fd(),
                0,
            )
        };
        if db_ptr == libc::MAP_FAILED {
            unsafe {
                libc::munmap(out_ptr, alloc_out);
                libc::munmap(in_ptr, alloc_in);
            }
            return Err(format!("mmap db_fd: {}", io::Error::last_os_error()));
        }

        eprintln!(
            "braun: NPU denoiser ready ({}x{} FP16 in {:.0} ms)",
            TILE_SIZE,
            TILE_SIZE,
            rsp.time_ns as f64 / 1e6
        );
        Ok(Self {
            sock,
            in_fd,
            out_fd,
            _db_fd: db_fd,
            in_map: in_ptr.cast::<u16>(),
            out_map: out_ptr.cast::<u16>(),
            db: db_ptr.cast::<NpudDoorbell>(),
            alloc_in,
            alloc_out,
            seq: 0,
        })
    }

    fn is_alive(&self) -> bool {
        !sock_peer_gone(self.sock.as_raw_fd())
    }

    fn in_slice_mut(&mut self) -> &mut [u16] {
        // SAFETY: `in_map` is mapped read-write for at least `TILE_SIZE * TILE_SIZE * 3` u16s.
        unsafe { std::slice::from_raw_parts_mut(self.in_map, TILE_SIZE * TILE_SIZE * 3) }
    }

    fn out_slice(&self) -> &[u16] {
        // SAFETY: `out_map` is mapped read-only for at least `TILE_SIZE * TILE_SIZE * 3` u16s.
        unsafe { std::slice::from_raw_parts(self.out_map, TILE_SIZE * TILE_SIZE * 3) }
    }

    fn execute_tile(&mut self) -> Result<(), String> {
        let prev_seq = self.seq;
        let next_seq = prev_seq.wrapping_add(1);
        self.seq = next_seq;

        // SAFETY: `self.db` points to the shared doorbell page mapped for this session.
        let db = unsafe { &*self.db };
        db.slot.store(0, Ordering::Relaxed);
        db.req_seq.store(next_seq, Ordering::SeqCst);
        if db.daemon_sleeping.load(Ordering::SeqCst) != 0 {
            unsafe {
                libc::syscall(
                    libc::SYS_futex,
                    &db.req_seq as *const AtomicU32,
                    libc::FUTEX_WAKE,
                    1i32,
                    std::ptr::null::<libc::timespec>(),
                    std::ptr::null::<u32>(),
                    0u32,
                );
            }
        }

        let deadline = Instant::now() + TILE_TIMEOUT;
        while db.rsp_seq.load(Ordering::Acquire) != next_seq {
            if Instant::now() >= deadline {
                return Err("npud tile execution timed out".into());
            }
            if !self.is_alive() {
                return Err("npud disconnected during tile execution".into());
            }
            db.client_sleeping.store(1, Ordering::SeqCst);
            if db.rsp_seq.load(Ordering::SeqCst) != next_seq {
                let ts = libc::timespec {
                    tv_sec: 1,
                    tv_nsec: 0,
                };
                unsafe {
                    libc::syscall(
                        libc::SYS_futex,
                        &db.rsp_seq as *const AtomicU32,
                        libc::FUTEX_WAIT,
                        prev_seq,
                        &ts as *const libc::timespec,
                        std::ptr::null::<u32>(),
                        0u32,
                    );
                }
            }
            db.client_sleeping.store(0, Ordering::Release);
        }

        let status = db.status;
        if status != 0 {
            return Err(format!("npud graphExecute failed (errno {})", -status));
        }
        Ok(())
    }
}

/// Ensures an `npud` denoise session is open and ready to process tiles.
/// Returns `Err` if `npud` is absent, lacks weights, or fails to initialize,
/// allowing the caller to fall back cleanly to the classical ISP before
/// skipping classical luma denoising.
pub fn prepare() -> Result<(), String> {
    let mut guard = SESSION
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.as_ref().is_some_and(NpuSession::is_alive) {
        return Ok(());
    }
    *guard = None;
    let sess = NpuSession::open()?;
    *guard = Some(sess);
    Ok(())
}

/// Converts IEEE 754 `f32` to `f16` bits (round-to-nearest-even).
#[inline]
pub(crate) fn f32_to_f16(x: f32) -> u16 {
    let u = x.to_bits();
    let sign = ((u >> 16) & 0x8000) as u16;
    let exp = ((u >> 23) & 0xff) as i32;
    let mant = u & 0x007f_ffff;

    if exp == 0xff {
        if mant == 0 {
            return sign | 0x7c00;
        }
        let nan_mant = ((mant >> 13) as u16).max(1);
        return sign | 0x7c00 | nan_mant;
    }

    let unbiased = exp - 127;
    if unbiased > 15 {
        return sign | 0x7c00;
    }
    if unbiased < -14 {
        if unbiased < -25 {
            return sign;
        }
        let full_mant = mant | 0x0080_0000;
        let shift = (-14 - unbiased) + 13;
        let rounded = full_mant >> shift;
        let rem = full_mant & ((1u32 << shift) - 1);
        let half = 1u32 << (shift - 1);
        let inc = u32::from(rem > half || (rem == half && (rounded & 1) != 0));
        return sign | (rounded + inc) as u16;
    }

    let f16_exp = (unbiased + 15) as u32;
    let round_bit = 0x1000u32;
    let rem = mant & 0x1fff;
    let mut frac = mant >> 13;
    if rem > round_bit || (rem == round_bit && (frac & 1) != 0) {
        frac += 1;
        if frac == 0x400 {
            let next_exp = f16_exp + 1;
            if next_exp >= 31 {
                return sign | 0x7c00;
            }
            return sign | ((next_exp as u16) << 10);
        }
    }
    sign | ((f16_exp as u16) << 10) | (frac as u16)
}

/// Converts IEEE 754 `f16` bits to `f32`.
#[inline]
pub(crate) fn f16_to_f32(h: u16) -> f32 {
    let sign = ((h & 0x8000) as u32) << 16;
    let exp = ((h >> 10) & 0x1f) as u32;
    let mant = (h & 0x03ff) as u32;
    if exp == 0 {
        if mant == 0 {
            return f32::from_bits(sign);
        }
        // Subnormal: mant * 2^-24
        let v = (mant as f32) * (1.0 / 16_777_216.0);
        return if sign != 0 { -v } else { v };
    }
    if exp == 31 {
        let bits = sign | 0x7f80_0000 | (mant << 13);
        return f32::from_bits(bits);
    }
    f32::from_bits(sign | ((exp + 112) << 23) | (mant << 13))
}

fn u8_to_f16_lut() -> [u16; 256] {
    let mut lut = [0u16; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
        *slot = f32_to_f16(i as f32 * (1.0 / 255.0));
    }
    lut
}

/// Computes sorted tile start offsets covering `0..len` with tile width `tile`
/// and nominal step `stride`. For images smaller than `tile`, returns `[0]`.
pub(crate) fn tile_starts(len: usize, tile: usize, stride: usize) -> Vec<usize> {
    if len <= tile {
        return vec![0];
    }
    let last = len - tile;
    let mut starts = Vec::new();
    let mut pos = 0usize;
    while pos < last {
        starts.push(pos);
        pos += stride;
    }
    starts.push(last);
    starts
}

/// Raised-cosine 1D feather weight for a pixel at local coordinate `t` in
/// `0..tile` inside a tile starting at `start` over an axis of length `len`.
///
/// The feather ramps smoothly from `0 -> 1` across the outer `overlap` pixels
/// on any side that abuts another tile, and stays `1.0` on true image borders.
pub(crate) fn feather_weights_1d(
    start: usize,
    len: usize,
    tile: usize,
    overlap: usize,
) -> Vec<f32> {
    let valid = len.saturating_sub(start).min(tile);
    let mut w = vec![1.0f32; valid];
    let has_left = start > 0;
    let has_right = start + tile < len;
    if has_left {
        let ramp = overlap.min(valid);
        for (i, slot) in w.iter_mut().enumerate().take(ramp) {
            let phase = std::f32::consts::PI * (i as f32 + 0.5) / overlap as f32;
            *slot *= 0.5 * (1.0 - phase.cos());
        }
    }
    if has_right {
        let ramp = overlap.min(valid);
        for k in 0..ramp {
            let idx = valid - 1 - k;
            let phase = std::f32::consts::PI * (k as f32 + 0.5) / overlap as f32;
            w[idx] *= 0.5 * (1.0 - phase.cos());
        }
    }
    w
}

/// Reflects an out-of-range coordinate `idx` into `0..len` for small-image
/// padding when `width < TILE_SIZE` or `height < TILE_SIZE`.
#[inline]
fn mirror_coord(idx: usize, len: usize) -> usize {
    if idx < len {
        return idx;
    }
    if len <= 1 {
        return 0;
    }
    let period = 2 * (len - 1);
    let m = idx % period;
    if m < len { m } else { period - m }
}

/// Runs tiled raised-cosine blended neural denoising across `pixels`
/// (`width x height` packed RGB8) using `run_tile` to transform each
/// `TILE_SIZE x TILE_SIZE x 3` FP16 tile.
fn run_tiled_rgb8<F>(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    mut run_tile: F,
) -> Result<(), String>
where
    F: FnMut(&[u16], &mut [u16]) -> Result<(), String>,
{
    if width == 0 || height == 0 {
        return Ok(());
    }
    if pixels.len() != width * height * 3 {
        return Err("rgb8 buffer length mismatch".into());
    }

    let lut = u8_to_f16_lut();
    let xs = tile_starts(width, TILE_SIZE, TILE_STRIDE);
    let ys = tile_starts(height, TILE_SIZE, TILE_STRIDE);

    // Keep only a TILE_SIZE-row ring buffer (~24 MB at 12 MP) instead of a
    // full-image float accumulator.
    let mut band = vec![[0.0f32; 4]; width * TILE_SIZE];
    let mut tile_in = vec![0u16; TILE_SIZE * TILE_SIZE * 3];
    let mut tile_out = vec![0u16; TILE_SIZE * TILE_SIZE * 3];
    let mut flushed_y = 0usize;

    for (yi, &y0) in ys.iter().enumerate() {
        let valid_h = height.saturating_sub(y0).min(TILE_SIZE);
        let wy = feather_weights_1d(y0, height, TILE_SIZE, TILE_OVERLAP);

        for &x0 in &xs {
            let valid_w = width.saturating_sub(x0).min(TILE_SIZE);
            let wx = feather_weights_1d(x0, width, TILE_SIZE, TILE_OVERLAP);

            // Pack RGB8 -> FP16 [0..1] tile (reflect-padding if image < TILE_SIZE).
            for ty in 0..TILE_SIZE {
                let sy = y0 + mirror_coord(ty, valid_h);
                let src_row = sy * width * 3;
                let dst_row = ty * TILE_SIZE * 3;
                if valid_w == TILE_SIZE {
                    let src = &pixels[src_row + x0 * 3..][..TILE_SIZE * 3];
                    let dst = &mut tile_in[dst_row..][..TILE_SIZE * 3];
                    for (d, &s) in dst.iter_mut().zip(src) {
                        *d = lut[s as usize];
                    }
                } else {
                    for tx in 0..TILE_SIZE {
                        let sx = x0 + mirror_coord(tx, valid_w);
                        let sp = src_row + sx * 3;
                        let dp = dst_row + tx * 3;
                        tile_in[dp] = lut[pixels[sp] as usize];
                        tile_in[dp + 1] = lut[pixels[sp + 1] as usize];
                        tile_in[dp + 2] = lut[pixels[sp + 2] as usize];
                    }
                }
            }

            run_tile(&tile_in, &mut tile_out)?;

            // Accumulate denoised FP16 tile with separable raised-cosine weights.
            for (ty, &wy_v) in wy.iter().enumerate().take(valid_h) {
                let y = y0 + ty;
                let band_row = (y % TILE_SIZE) * width;
                let src_row = ty * TILE_SIZE * 3;
                for (tx, &wx_v) in wx.iter().enumerate().take(valid_w) {
                    let w = wx_v * wy_v;
                    let sp = src_row + tx * 3;
                    let r = f16_to_f32(tile_out[sp]);
                    let g = f16_to_f32(tile_out[sp + 1]);
                    let b = f16_to_f32(tile_out[sp + 2]);
                    let acc = &mut band[band_row + x0 + tx];
                    acc[0] += r * w;
                    acc[1] += g * w;
                    acc[2] += b * w;
                    acc[3] += w;
                }
            }
        }

        // Flush every row that no subsequent tile row can overlap.
        let done_y = if yi + 1 < ys.len() {
            ys[yi + 1]
        } else {
            height
        };
        for y in flushed_y..done_y {
            let band_row = (y % TILE_SIZE) * width;
            let dst_row = y * width * 3;
            for x in 0..width {
                let acc = &mut band[band_row + x];
                let inv = if acc[3] > 1e-6 { 255.0 / acc[3] } else { 0.0 };
                let dp = dst_row + x * 3;
                pixels[dp] = (acc[0] * inv).round().clamp(0.0, 255.0) as u8;
                pixels[dp + 1] = (acc[1] * inv).round().clamp(0.0, 255.0) as u8;
                pixels[dp + 2] = (acc[2] * inv).round().clamp(0.0, 255.0) as u8;
                *acc = [0.0; 4];
            }
        }
        flushed_y = done_y;
    }

    Ok(())
}

/// Runs `NAFNet-SIDD-width32` FP16 denoising in place on an upright RGB8 photo
/// over `@denial-npud`, returning elapsed wall time on success.
pub fn denoise_rgb8(pixels: &mut [u8], width: usize, height: usize) -> Result<Duration, String> {
    if width == 0 || height == 0 {
        return Ok(Duration::ZERO);
    }
    let started = Instant::now();
    let mut guard = SESSION
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !guard.as_ref().is_some_and(NpuSession::is_alive) {
        *guard = None;
        *guard = Some(NpuSession::open()?);
    }
    let sess = guard.as_mut().unwrap();

    let res = run_tiled_rgb8(pixels, width, height, |in_f16, out_f16| {
        let in_fd = sess.in_fd.as_raw_fd();
        let out_fd = sess.out_fd.as_raw_fd();
        dma_sync(in_fd, DMA_BUF_SYNC_START | DMA_BUF_SYNC_WRITE);
        sess.in_slice_mut().copy_from_slice(in_f16);
        dma_sync(in_fd, DMA_BUF_SYNC_END | DMA_BUF_SYNC_WRITE);

        sess.execute_tile()?;

        dma_sync(out_fd, DMA_BUF_SYNC_START | DMA_BUF_SYNC_READ);
        out_f16.copy_from_slice(sess.out_slice());
        dma_sync(out_fd, DMA_BUF_SYNC_END | DMA_BUF_SYNC_READ);
        Ok(())
    });

    if res.is_err() || ACTIVE_CAMERA_SESSIONS.load(Ordering::Acquire) == 0 {
        *guard = None;
    }
    res?;
    Ok(started.elapsed())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f16_round_trip_covers_all_srgb_and_edge_cases() {
        for v in 0u8..=255 {
            let f = v as f32 / 255.0;
            let h = f32_to_f16(f);
            let back = f16_to_f32(h);
            assert!(
                (back - f).abs() < 5e-4,
                "u8 {v}: {f} -> 0x{h:04x} -> {back}"
            );
            assert_eq!((back * 255.0).round() as u8, v);
        }
        assert_eq!(f16_to_f32(f32_to_f16(0.0)), 0.0);
        assert_eq!(f16_to_f32(f32_to_f16(-0.5)), -0.5);
        assert_eq!(f16_to_f32(f32_to_f16(1.0)), 1.0);
        assert_eq!(f16_to_f32(f32_to_f16(65504.0)), 65504.0);
        // Subnormal round-trip
        let tiny = 1.0f32 / 1_048_576.0; // 2^-20
        assert!((f16_to_f32(f32_to_f16(tiny)) - tiny).abs() < 1e-7);
        // Every finite f16 decodes to finite f32 and re-encodes identically.
        for bits in 0u16..=u16::MAX {
            let exp = (bits >> 10) & 0x1f;
            if exp == 31 {
                continue;
            }
            let f = f16_to_f32(bits);
            assert!(f.is_finite(), "bits=0x{bits:04x}");
            assert_eq!(f32_to_f16(f), bits, "round-trip failed for 0x{bits:04x}");
        }
    }

    #[test]
    fn tiled_blend_identity_is_bit_exact_across_sizes() {
        for (w, h) in [(64, 48), (512, 512), (513, 513), (1000, 700), (1200, 960)] {
            let orig: Vec<u8> = (0..w * h)
                .flat_map(|i| {
                    let x = i % w;
                    let y = i / w;
                    [
                        ((x * 7 + y * 3) % 256) as u8,
                        ((x * 5 + y * 11) % 256) as u8,
                        ((x * 13 + y * 2) % 256) as u8,
                    ]
                })
                .collect();
            let mut got = orig.clone();
            let mut tiles = 0usize;
            run_tiled_rgb8(&mut got, w, h, |inp, out| {
                out.copy_from_slice(inp);
                tiles += 1;
                Ok(())
            })
            .expect("identity tiled pass should succeed");
            assert!(tiles >= 1);
            assert_eq!(got, orig, "mismatch on {w}x{h} ({tiles} tiles)");
        }
    }

    #[test]
    fn tile_starts_and_feather_weights_cover_phone_resolutions() {
        for len in [64, 512, 1080, 2304, 3072, 4096] {
            let starts = tile_starts(len, TILE_SIZE, TILE_STRIDE);
            let mut w_sum = vec![0.0f32; len];
            for &s in &starts {
                let w = feather_weights_1d(s, len, TILE_SIZE, TILE_OVERLAP);
                for (i, &val) in w.iter().enumerate() {
                    assert!(val > 0.0, "zero weight at len={len} start={s} i={i}");
                    w_sum[s + i] += val;
                }
            }
            for (x, &sum) in w_sum.iter().enumerate() {
                assert!(
                    sum >= 0.999,
                    "under-covered pixel x={x} len={len} sum={sum}"
                );
            }
        }
    }
}
