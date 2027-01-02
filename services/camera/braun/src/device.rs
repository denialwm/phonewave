//! A camera routed to memory and streaming, through qcom-camss (one CSIPHY to
//! CSID 0 to VFE 0's raw dump) or gs201-csis (sensor to CSIS link to CSIS WDMA).
//! Nothing on the way processes the frames: they arrive as the sensor's packed
//! 10-bit Bayer samples, and everything after that is braun's (`isp`, `photo`).

use std::cell::Cell;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::Arc;

use crate::camera::{Camera, Pipeline};
use crate::media::Graph;
use crate::ois::{self, OisGuard};
use crate::v4l2::{
    self, Buffer, BufferMem, ExportBuffer, Format, FormatFmt, PixFormat, PixFormatMplane, Plane,
    RequestBuffers, cid, ioctl,
};

const CSID: &str = "msm_csid0";
const RDI: &str = "msm_vfe0_rdi0";
const VIDEO: &str = "msm_vfe0_video0";
/// The most CSIPHYs and CSIDs a camss SoC has; links to the ones a graph
/// lacks are off already.
const CSIPHYS: u32 = 8;
const CSIDS: u32 = 5;
/// Buffers queued to the video node.
const BUFFERS: u32 = 4;

/// One mmap'd capture buffer (plus its exported DMA-BUF fd when supported).
struct Mapping {
    data: *mut u8,
    length: usize,
    dmabuf: Option<OwnedFd>,
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: mapped by `Device::open` with this length.
        unsafe { libc::munmap(self.data.cast(), self.length) };
    }
}

/// A frame the driver handed over; it goes back with the next `frame`.
pub struct Frame<'a> {
    pub index: usize,
    pub data: &'a [u8],
    pub stride: usize,
}

pub struct Device {
    pub camera: Arc<Camera>,
    sensor: File,
    /// Held open while streaming: the focus motor powers down a second
    /// after its node closes.
    lens: Option<File>,
    /// Active OIS session, mutually excluded across all cameras on the shared
    /// gyro AUX-SPI bus and soft-parked on close/drop.
    ois: Option<OisGuard<'static>>,
    video: File,
    buf_type: u32,
    buffers: Vec<Mapping>,
    stride: usize,
    /// A frame is out with the caller.
    held: Option<u32>,
    /// Default and max `V4L2_CID_VBLANK` when the sensor supports extending
    /// frame time for long-exposure still bursts.
    vblank_default: Option<i32>,
    vblank_max: Option<i32>,
    vblank_current: Cell<Option<i32>>,
    /// Sensor lines reserved between VTS (`height + vblank`) and max exposure.
    vblank_margin: u32,
}

// The mappings are only touched from the thread that owns the device.
unsafe impl Send for Device {}

impl Device {
    /// Routes `camera` through its media pipeline, sets every pad to its mode
    /// and starts streaming. When `gpu_dmabuf` is true, MediaTek buffers are
    /// requested coherent (zero CPU cache invalidation per preview frame since
    /// the GPU reads the DMA-BUF directly from DRAM).
    pub fn open(camera: Arc<Camera>, gpu_dmabuf: bool) -> io::Result<Self> {
        // Ensure any previously active OIS releases the shared gyro SPI bus
        // before opening or streaming the next camera.
        ois::arbiter().park_all();
        let graph = Graph::open(&camera.media)?;
        let format = |file: &File, pad: u32| {
            v4l2::set_subdev_format(
                file,
                pad,
                camera.width,
                camera.height,
                camera.bayer.mbus_code(),
            )
        };
        let sensor = graph.node(&camera.entity)?;
        let (video, buf_type, pixelformat, min_stride, req_flags) = match &camera.pipeline {
            Pipeline::QcomCamss => {
                for index in 0..CSIPHYS {
                    graph.link(&format!("msm_csiphy{index}"), 1, CSID, 0, false)?;
                }
                for index in 1..CSIDS {
                    graph.link(&format!("msm_csid{index}"), 1, RDI, 0, false)?;
                }
                graph.link(&camera.phy, 1, CSID, 0, true)?;
                graph.link(CSID, 1, RDI, 0, true)?;

                format(&sensor, 0)?;
                let phy = graph.node(&camera.phy)?;
                format(&phy, 0)?;
                format(&phy, 1)?;
                let csid = graph.node(CSID)?;
                format(&csid, 0)?;
                format(&csid, 1)?;
                let rdi = graph.node(RDI)?;
                format(&rdi, 0)?;
                format(&rdi, 1)?;
                (
                    graph.node(VIDEO)?,
                    v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE,
                    camera.bayer.fourcc(),
                    camera.width as usize * 5 / 4,
                    0,
                )
            }
            Pipeline::MtkSeninf { camsv, video } => {
                graph.link(&camera.entity, 0, &camera.phy, 0, true)?;
                graph.link(&camera.phy, 1, camsv, 0, true)?;

                format(&sensor, 0)?;
                let phy = graph.node(&camera.phy)?;
                format(&phy, 0)?;
                let camsv_sd = graph.node(camsv)?;
                format(&camsv_sd, 0)?;
                (
                    graph.node(video)?,
                    v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE,
                    camera.bayer.fourcc_u16(),
                    camera.width as usize * 2,
                    if gpu_dmabuf {
                        0
                    } else {
                        v4l2::MEMORY_FLAG_NON_COHERENT
                    },
                )
            }
            Pipeline::Csis => {
                let phy_entity = graph.entity(&camera.phy)?;
                let wdma = graph
                    .sinks_of(phy_entity)
                    .into_iter()
                    .next()
                    .ok_or_else(|| io::Error::other("CSIS link has no WDMA video node"))?;

                format(&sensor, 0)?;
                let phy = graph.node(&camera.phy)?;
                format(&phy, 0)?;
                format(&phy, 1)?;
                (
                    graph.node(&wdma.name)?,
                    v4l2::BUF_TYPE_VIDEO_CAPTURE,
                    camera.bayer.fourcc(),
                    camera.width as usize * 5 / 4,
                    0,
                )
            }
        };
        let lens = match &camera.lens {
            Some(lens) if lens.entity == camera.entity => Some(sensor.try_clone()?),
            Some(lens) => Some(graph.node(&lens.entity)?),
            None => None,
        };

        let mut format = if buf_type == v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE {
            Format {
                kind: buf_type,
                _pad: 0,
                fmt: FormatFmt {
                    pix_mp: PixFormatMplane {
                        width: camera.width,
                        height: camera.height,
                        pixelformat,
                        field: v4l2::FIELD_NONE,
                        num_planes: 1,
                        ..Default::default()
                    },
                },
            }
        } else {
            Format {
                kind: buf_type,
                _pad: 0,
                fmt: FormatFmt {
                    pix: PixFormat {
                        width: camera.width,
                        height: camera.height,
                        pixelformat,
                        field: v4l2::FIELD_NONE,
                        ..Default::default()
                    },
                },
            }
        };
        ioctl(&video, v4l2::VIDIOC_S_FMT, &mut format)?;
        // SAFETY: the driver filled the union member `buf_type` selects.
        let stride = unsafe {
            if buf_type == v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE {
                format.fmt.pix_mp.planes[0].bytesperline as usize
            } else {
                format.fmt.pix.bytesperline as usize
            }
        };
        if stride < min_stride {
            return Err(io::Error::other("video node refused the raw format"));
        }

        let mut request = RequestBuffers {
            count: BUFFERS,
            kind: buf_type,
            memory: v4l2::MEMORY_MMAP,
            flags: req_flags,
            ..Default::default()
        };
        if ioctl(&video, v4l2::VIDIOC_REQBUFS, &mut request).is_err() && req_flags != 0 {
            request.flags = 0;
            ioctl(&video, v4l2::VIDIOC_REQBUFS, &mut request)?;
        }
        let (vblank_default, vblank_max, vblank_margin) = match (
            v4l2::range(&sensor, cid::VBLANK),
            v4l2::value(&sensor, cid::VBLANK),
        ) {
            (Ok(range), Ok(cur)) if range.max > cur => {
                let cur_i = cur.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
                let max_i = range.max.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
                let margin =
                    ((camera.height as i64 + cur) - camera.max_lines as i64).clamp(4, 256) as u32;
                (Some(cur_i), Some(max_i), margin)
            }
            _ => (None, None, 16),
        };
        let mut device = Self {
            camera,
            sensor,
            lens,
            ois: None,
            video,
            buf_type,
            buffers: Vec::new(),
            stride,
            held: None,
            vblank_default,
            vblank_max,
            vblank_current: Cell::new(vblank_default),
            vblank_margin,
        };
        for index in 0..request.count {
            let mut planes = [Plane::default(); 1];
            let mut buffer = device.buffer(index, &mut planes);
            ioctl(&device.video, v4l2::VIDIOC_QUERYBUF, &mut buffer)?;
            let (length, offset) = if device.buf_type == v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE {
                (planes[0].length as usize, planes[0].mem_offset as libc::off_t)
            } else {
                // SAFETY: single-plane capture uses `m.offset`.
                let offset = unsafe { buffer.m.offset } as libc::off_t;
                (buffer.length as usize, offset)
            };
            // SAFETY: maps the driver's buffer at the offset it gave.
            let data = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    length,
                    libc::PROT_READ,
                    libc::MAP_SHARED,
                    device.video.as_raw_fd(),
                    offset,
                )
            };
            if data == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            let mut exp = ExportBuffer {
                kind: device.buf_type,
                index,
                plane: 0,
                flags: (libc::O_RDONLY | libc::O_CLOEXEC) as u32,
                ..Default::default()
            };
            let dmabuf =
                if ioctl(&device.video, v4l2::VIDIOC_EXPBUF, &mut exp).is_ok() && exp.fd >= 0 {
                    // SAFETY: kernel just created this fd for us via VIDIOC_EXPBUF.
                    Some(unsafe { OwnedFd::from_raw_fd(exp.fd) })
                } else {
                    None
                };
            device.buffers.push(Mapping {
                data: data.cast(),
                length,
                dmabuf,
            });
            device.queue(index)?;
        }
        let mut kind = device.buf_type as i32;
        ioctl(&device.video, v4l2::VIDIOC_STREAMON, &mut kind)?;
        match ois::open_for_camera(&device.camera, &graph) {
            Ok(guard) => device.ois = guard,
            Err(error) => eprintln!(
                "braun: {}: OIS unavailable ({error}); streaming without OIS",
                device.camera.id
            ),
        }
        Ok(device)
    }

    fn buffer(&self, index: u32, planes: &mut [Plane; 1]) -> Buffer {
        let (m, length) = if self.buf_type == v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE {
            (BufferMem { planes: planes.as_mut_ptr() }, 1)
        } else {
            (BufferMem { offset: 0 }, 0)
        };
        Buffer {
            index,
            kind: self.buf_type,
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
            m,
            length,
            reserved2: 0,
            request_fd: 0,
        }
    }

    fn queue(&self, index: u32) -> io::Result<()> {
        let mut planes = [Plane::default(); 1];
        let mut buffer = self.buffer(index, &mut planes);
        ioctl(&self.video, v4l2::VIDIOC_QBUF, &mut buffer)
    }

    /// Waits up to a second for the next frame.
    pub fn frame(&mut self) -> io::Result<Frame<'_>> {
        self.dequeue(false)
    }

    /// Waits up to a second for a frame, then drains any newer frames already
    /// queued by the driver so live preview stays on the freshest frame.
    pub fn latest_frame(&mut self) -> io::Result<Frame<'_>> {
        self.dequeue(true)
    }

    fn dequeue(&mut self, drain: bool) -> io::Result<Frame<'_>> {
        if let Some(index) = self.held.take() {
            self.queue(index)?;
        }
        let mut poll = libc::pollfd {
            fd: self.video.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one pollfd for the video node (2 s timeout accommodates long
        // VBLANK-extended still exposures up to ~200 ms plus sensor settle).
        let ready = unsafe { libc::poll(&mut poll, 1, 2000) };
        if ready == 0 {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "no frame from the sensor",
            ));
        }
        if ready < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut planes = [Plane::default(); 1];
        let mut buffer = self.buffer(0, &mut planes);
        ioctl(&self.video, v4l2::VIDIOC_DQBUF, &mut buffer)?;
        let mut index = buffer.index;
        if drain {
            for _ in 0..self.buffers.len() {
                poll.revents = 0;
                // SAFETY: non-blocking poll to check for a fresher frame.
                if unsafe { libc::poll(&mut poll, 1, 0) } <= 0 {
                    break;
                }
                self.queue(index)?;
                let mut next = self.buffer(0, &mut planes);
                ioctl(&self.video, v4l2::VIDIOC_DQBUF, &mut next)?;
                index = next.index;
            }
        }
        self.held = Some(index);
        let mapping = &self.buffers[index as usize];
        let size = self.stride * self.camera.height as usize;
        // SAFETY: the driver filled this buffer and gave it back; it is not
        // queued again until the frame is dropped by the next `frame`.
        let data = unsafe { std::slice::from_raw_parts(mapping.data, size.min(mapping.length)) };
        Ok(Frame {
            index: index as usize,
            data,
            stride: self.stride,
        })
    }

    /// Bytes per row of a frame.
    pub fn stride(&self) -> usize {
        self.stride
    }

    /// Exported DMA-BUF fds and byte lengths for each capture buffer.
    pub fn dmabufs(&self) -> Vec<Option<(RawFd, usize)>> {
        self.buffers
            .iter()
            .map(|buf| buf.dmabuf.as_ref().map(|fd| (fd.as_raw_fd(), buf.length)))
            .collect()
    }

    /// Byte length of the largest capture buffer.
    pub fn max_frame_bytes(&self) -> usize {
        self.buffers.iter().map(|buf| buf.length).max().unwrap_or(0)
    }

    /// Maximum shutter lines usable for a handheld still burst.
    ///
    /// Normal HDR/DRO bursts stay at the 30 fps preview cap (`<= 33 ms`) to
    /// freeze hand shake and avoid multi-second capture holds. Night mode
    /// extends `V4L2_CID_VBLANK` up to 100 ms with hardware OIS (150 ms when
    /// low-light brightening is active) and up to 100 ms without OIS so dark
    /// scenes collect real optical photons while keeping handheld bursts sharp.
    /// Outside Night mode, low-light brightening extends shutters gently up to
    /// 100 ms with OIS (50 ms without OIS).
    pub fn max_burst_lines(&self, night: bool, brighten: bool) -> u32 {
        if !night && !brighten {
            return self.camera.max_lines;
        }
        let Some(max_vb) = self.vblank_max else {
            return self.camera.max_lines;
        };
        let has_ois = self.ois.is_some() || self.camera.ois.is_some();
        let target_us = match (night, brighten, has_ois) {
            (true, true, true) => 150_000.0,
            (true, false, true) => 100_000.0,
            (true, _, false) => 100_000.0,
            (false, true, true) => 100_000.0,
            (false, true, false) => 50_000.0,
            (false, false, _) => return self.camera.max_lines,
        };
        let want = (target_us / self.camera.line_us.max(1e-6)) as u32;
        let hw_max = (self.camera.height as i64 + max_vb as i64 - self.vblank_margin as i64)
            .max(self.camera.max_lines as i64) as u32;
        let step = self.camera.line_step.max(1);
        (want.min(hw_max) / step * step).max(self.camera.max_lines)
    }

    /// Sets the exposure in lines and the analogue gain, when its codes are
    /// known; the sensor takes them a few frames later. Extends `V4L2_CID_VBLANK`
    /// automatically when `lines > camera.max_lines` and restores default
    /// `VBLANK` once exposure returns to preview range.
    pub fn expose(&self, lines: u32, gain: f32) -> io::Result<()> {
        let mut applied_lines = lines;
        if let (Some(def_vb), Some(max_vb)) = (self.vblank_default, self.vblank_max) {
            let target_vb = if lines > self.camera.max_lines {
                (lines as i64 + self.vblank_margin as i64 - self.camera.height as i64)
                    .clamp(def_vb as i64, max_vb as i64) as i32
            } else {
                def_vb
            };
            let cur_vb = self.vblank_current.get().unwrap_or(def_vb);
            if target_vb > cur_vb {
                // Raise VBLANK before raising EXPOSURE so the kernel widens the
                // exposure control's upper bound first.
                if v4l2::set(&self.sensor, cid::VBLANK, target_vb).is_ok() {
                    self.vblank_current.set(Some(target_vb));
                } else {
                    applied_lines = lines.min(self.camera.max_lines);
                }
                v4l2::set(&self.sensor, cid::EXPOSURE, applied_lines as i32)?;
            } else if target_vb < cur_vb {
                // Lower EXPOSURE before shrinking VBLANK so the current exposure
                // stays within the narrower frame length.
                v4l2::set(&self.sensor, cid::EXPOSURE, applied_lines as i32)?;
                if v4l2::set(&self.sensor, cid::VBLANK, target_vb).is_ok() {
                    self.vblank_current.set(Some(target_vb));
                }
            } else {
                v4l2::set(&self.sensor, cid::EXPOSURE, applied_lines as i32)?;
            }
        } else {
            v4l2::set(
                &self.sensor,
                cid::EXPOSURE,
                applied_lines.min(self.camera.max_lines) as i32,
            )?;
        }
        match self.camera.gain_code(gain) {
            Some(code) => v4l2::set(&self.sensor, cid::ANALOGUE_GAIN, code as i32),
            None => Ok(()),
        }
    }

    /// Moves the lens; returns once the motor has taken the position.
    pub fn focus(&self, position: u32) -> io::Result<()> {
        match &self.lens {
            Some(lens) => v4l2::set(lens, cid::FOCUS_ABSOLUTE, position as i32),
            None => Ok(()),
        }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // Restore default VBLANK (30 fps) before stopping the stream so the
        // next consumer starts at the nominal frame rate.
        if let Some(def_vb) = self.vblank_default
            && self.vblank_current.get() != Some(def_vb)
        {
            let _ = v4l2::set(&self.sensor, cid::EXPOSURE, self.camera.max_lines as i32);
            let _ = v4l2::set(&self.sensor, cid::VBLANK, def_vb);
        }
        // Park and release OIS synchronously BEFORE STREAMOFF so controllers
        // sharing power rails with the image sensor finish their soft-landing
        // park ramp while those rails are still active.
        self.ois.take();
        let mut kind = self.buf_type as i32;
        let _ = ioctl(&self.video, v4l2::VIDIOC_STREAMOFF, &mut kind);
        self.buffers.clear();
        let mut request = RequestBuffers {
            count: 0,
            kind: self.buf_type,
            memory: v4l2::MEMORY_MMAP,
            ..Default::default()
        };
        let _ = ioctl(&self.video, v4l2::VIDIOC_REQBUFS, &mut request);
    }
}
