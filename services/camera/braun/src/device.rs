//! A camera routed to memory and streaming, through qcom-camss: the sensor's
//! CSIPHY to CSID 0 to the first raw dump interface of VFE 0, so one camera
//! streams at a time. Nothing on the way processes the frames: they arrive
//! as the sensor's packed 10- or 12-bit Bayer samples, and everything after
//! that is braun's (`isp`, `photo`).

use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::Arc;

use crate::camera::{Camera, Pipeline};
use crate::media::Graph;
use crate::timing;
use crate::v4l2::{
    self, Buffer, ExportBuffer, Format, PixFormatMplane, Plane, RequestBuffers, cid, ioctl,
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
    /// When the driver says it was taken, in microseconds of the
    /// monotonic clock; 0 when it does not say.
    pub time_us: i64,
    /// The driver's frame count: a gap is frames lost.
    pub sequence: u32,
}

pub struct Device {
    pub camera: Arc<Camera>,
    sensor: File,
    /// Held open while streaming: the focus motor powers down a second
    /// after its node closes.
    lens: Option<File>,
    video: File,
    buffers: Vec<Mapping>,
    stride: usize,
    /// A frame is out with the caller.
    held: Option<u32>,
}

// The mappings are only touched from the thread that owns the device.
unsafe impl Send for Device {}

impl Device {
    /// Routes `camera` through its media pipeline, sets every pad to `mode`
    /// and starts streaming, at `fps` frames a second if asked (and the
    /// sensor can), otherwise at the mode's own rate. The device's camera
    /// is `camera` in that mode, with its timing. When `gpu_dmabuf` is
    /// true, MediaTek buffers are requested coherent (zero CPU cache
    /// invalidation per preview frame since the GPU reads the DMA-BUF
    /// directly from DRAM).
    pub fn open(
        camera: &Camera,
        mode: (u32, u32),
        fps: Option<u32>,
        gpu_dmabuf: bool,
    ) -> io::Result<Self> {
        let mut moded = camera.clone();
        (moded.width, moded.height) = mode;
        let camera = &moded;
        let graph = Graph::open(&camera.media)?;
        let format = |file: &File, pad: u32| {
            v4l2::set_subdev_format(
                file,
                pad,
                camera.width,
                camera.height,
                camera.bayer.mbus_code(camera.bits),
            )
        };
        let sensor = graph.node(&camera.entity)?;
        let (video, pixelformat, min_stride, req_flags) = match &camera.pipeline {
            Pipeline::QcomCamss => {
                for index in 0..CSIPHYS {
                    graph.link(&format!("msm_csiphy{index}"), 1, CSID, 0, false)?;
                }
                for index in 1..CSIDS {
                    graph.link(&format!("msm_csid{index}"), 1, RDI, 0, false)?;
                }
                // A CSIPHY feeds one CSID: free the camera's from any other.
                for index in 1..CSIDS {
                    graph.link(&camera.phy, 1, &format!("msm_csid{index}"), 0, false)?;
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
                    camera.bayer.fourcc(camera.bits),
                    camera.width as usize * camera.bits as usize / 8,
                    0,
                )
            }
            Pipeline::MtkSeninf { .. } if camera.bits != 10 => {
                return Err(io::Error::other("CAMSV is read at 10 bits only"));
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
                    camera.bayer.fourcc_u16(),
                    camera.width as usize * 2,
                    if gpu_dmabuf {
                        0
                    } else {
                        v4l2::MEMORY_FLAG_NON_COHERENT
                    },
                )
            }
        };
        let lens = match &camera.lens {
            Some(lens) => Some(graph.node(&lens.entity)?),
            None => None,
        };
        let camera = Arc::new(timed(moded.clone(), &sensor, fps));

        let mut format = Format {
            kind: v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE,
            _pad: 0,
            pix: PixFormatMplane {
                width: camera.width,
                height: camera.height,
                pixelformat,
                field: v4l2::FIELD_NONE,
                num_planes: 1,
                ..Default::default()
            },
            _rest: [0; 200 - size_of::<PixFormatMplane>()],
            _align: [],
        };
        ioctl(&video, v4l2::VIDIOC_S_FMT, &mut format)?;
        let plane = format.pix.planes[0];
        let stride = plane.bytesperline as usize;
        if stride < min_stride {
            return Err(io::Error::other("video node refused the raw format"));
        }

        let mut request = RequestBuffers {
            count: BUFFERS,
            kind: v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE,
            memory: v4l2::MEMORY_MMAP,
            flags: req_flags,
            ..Default::default()
        };
        if ioctl(&video, v4l2::VIDIOC_REQBUFS, &mut request).is_err() && req_flags != 0 {
            request.flags = 0;
            ioctl(&video, v4l2::VIDIOC_REQBUFS, &mut request)?;
        }
        let mut device = Self {
            camera,
            sensor,
            lens,
            video,
            buffers: Vec::new(),
            stride,
            held: None,
        };
        for index in 0..request.count {
            let mut planes = [Plane::default(); 1];
            let mut buffer = device.buffer(index, &mut planes);
            ioctl(&device.video, v4l2::VIDIOC_QUERYBUF, &mut buffer)?;
            let length = planes[0].length as usize;
            // SAFETY: maps the driver's buffer at the offset it gave.
            let data = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    length,
                    libc::PROT_READ,
                    libc::MAP_SHARED,
                    device.video.as_raw_fd(),
                    planes[0].mem_offset as libc::off_t,
                )
            };
            if data == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            let mut exp = ExportBuffer {
                kind: v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE,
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
        let mut kind = v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE as i32;
        ioctl(&device.video, v4l2::VIDIOC_STREAMON, &mut kind)?;
        // A driver may take on a mode's timing only once it streams: the
        // blanking for `fps` is set again by the line time it has now.
        if let Some(line_us) = line_time(&device.sensor, device.camera.width)
            && (line_us / device.camera.line_us - 1.0).abs() > 1e-3
        {
            eprintln!(
                "braun: {}: streaming, the line time is {line_us:.3} us, not {:.3}",
                device.camera.id, device.camera.line_us
            );
            device.camera = Arc::new(timed((*device.camera).clone(), &device.sensor, fps));
        }
        Ok(device)
    }

    fn buffer(&self, index: u32, planes: &mut [Plane; 1]) -> Buffer {
        Buffer {
            index,
            kind: v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE,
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
            length: 1,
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

    /// Waits up to a second for the next frame, without dropping any; when
    /// the caller is slow, the driver drops them, and `sequence` shows it.
    pub fn next_frame(&mut self) -> io::Result<Frame<'_>> {
        self.dequeue(false)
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
        // SAFETY: one pollfd for the video node.
        let ready = unsafe { libc::poll(&mut poll, 1, 1000) };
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
        let mut time_us = v4l2::micros(buffer.timestamp);
        let mut sequence = buffer.sequence;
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
                time_us = v4l2::micros(next.timestamp);
                sequence = next.sequence;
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
            time_us,
            sequence,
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

    /// Sets the exposure in lines and the analogue gain, when its codes are
    /// known; the sensor takes them a few frames later.
    pub fn expose(&self, lines: u32, gain: f32) -> io::Result<()> {
        v4l2::set(&self.sensor, cid::EXPOSURE, lines as i32)?;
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

/// Exposure lines past the frame's lines the sensor needs, when its
/// driver does not say by its exposure range.
const EXPOSURE_MARGIN: i64 = 8;

/// The line time of the mode `sensor` is in, `width` pixels wide, from its
/// horizontal blanking and pixel rate as they are now: both change with the
/// mode.
fn line_time(sensor: &File, width: u32) -> Option<f32> {
    let hblank = v4l2::value(sensor, cid::HBLANK).ok()?;
    let pixel_rate = v4l2::value(sensor, cid::PIXEL_RATE).ok()?;
    timing::line_us(width, hblank, pixel_rate)
}

/// `camera`, in the mode its sensor was just set to, with that mode's
/// timing, run at `fps` if asked and the sensor can: the frame time is the
/// line time by the lines and the vertical blanking. The line time is read
/// first, as the blanking for `fps` and the exposure both count in lines.
fn timed(mut camera: Camera, sensor: &File, fps: Option<u32>) -> Camera {
    match line_time(sensor, camera.width) {
        Some(line_us) => camera.line_us = line_us,
        None => eprintln!(
            "braun: {}: no line time for {}x{}: {:.3} us kept",
            camera.id, camera.width, camera.height, camera.line_us
        ),
    }
    if let Ok(range) = v4l2::range(sensor, cid::VBLANK) {
        let blanking = timing::Blanking {
            min: range.min,
            max: range.max,
            step: range.step,
            default: range.default,
        };
        let value = timing::vblank(fps, camera.line_us, camera.height, blanking);
        match v4l2::set(sensor, cid::VBLANK, value as i32) {
            Ok(()) => eprintln!(
                "braun: {}: {}x{}, {:.3} us lines, {:.2} fps (vertical blanking {value})",
                camera.id,
                camera.width,
                camera.height,
                camera.line_us,
                timing::fps(camera.line_us, camera.height, value)
            ),
            Err(error) => eprintln!("braun: {}: vertical blanking: {error}", camera.id),
        }
    }
    // The longest exposure is one frame, less what the sensor keeps for
    // itself; the driver says so once the blanking is set.
    if let Ok(exposure) = v4l2::range(sensor, cid::EXPOSURE) {
        let lines = v4l2::value(sensor, cid::VBLANK).map_or(i64::MAX, |vblank| {
            camera.height as i64 + vblank - EXPOSURE_MARGIN
        });
        camera.min_lines = exposure.min.max(1) as u32;
        camera.max_lines = exposure.max.min(lines).max(exposure.min.max(1)) as u32;
        camera.line_step = exposure.step.max(1) as u32;
    }
    camera
}

impl Drop for Device {
    fn drop(&mut self) {
        let mut kind = v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE as i32;
        let _ = ioctl(&self.video, v4l2::VIDIOC_STREAMOFF, &mut kind);
        self.buffers.clear();
        let mut request = RequestBuffers {
            count: 0,
            kind: v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE,
            memory: v4l2::MEMORY_MMAP,
            ..Default::default()
        };
        let _ = ioctl(&self.video, v4l2::VIDIOC_REQBUFS, &mut request);
    }
}
