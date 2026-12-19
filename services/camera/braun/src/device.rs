//! A camera routed to memory and streaming, through qcom-camss: the sensor's
//! CSIPHY to CSID 0 to the first raw dump interface of VFE 0, so one camera
//! streams at a time. Nothing on the way processes the frames: they arrive
//! as the sensor's packed 10-bit Bayer samples, and everything after that is
//! braun's (`isp`, `photo`).

use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::Arc;

use crate::camera::{Camera, Pipeline};
use crate::media::Graph;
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
    pub sequence: u32,
    pub(crate) lens: Option<&'a File>,
    pub index: usize,
    pub data: &'a [u8],
    pub stride: usize,
}

impl Frame<'_> {
    // The buffer remains dequeued while the independent lens moves.
    pub fn focus(&self, position: u32) -> io::Result<()> {
        let lens = self
            .lens
            .ok_or_else(|| io::Error::other("DW9841 unavailable"))?;
        v4l2::set(lens, cid::FOCUS_ABSOLUTE, position as i32)
    }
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
    /// Routes `camera` through its media pipeline, sets every pad to its mode
    /// and starts streaming. When `gpu_dmabuf` is true, MediaTek buffers are
    /// requested coherent (zero CPU cache invalidation per preview frame since
    /// the GPU reads the DMA-BUF directly from DRAM).
    pub fn open(camera: Arc<Camera>, gpu_dmabuf: bool) -> io::Result<Self> {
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
        let (video, pixelformat, min_stride, req_flags) = match &camera.pipeline {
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
            // Allow extra dequeue latency during an IMX650 lens/preview change.
            count: if crate::camera::xperia() && camera.id == "imx650" {
                8
            } else {
                BUFFERS
            },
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
        // The IMX650 shares its capture queue with the renderer. Import
        // the buffers before starting its 60 Hz stream, including on switch.
        if !crate::camera::xperia() || device.camera.id != "imx650" {
            device.stream_on()?;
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

    // No buffer may be in use by the preview renderer when called. STREAMOFF
    // returns the entire queue. Keep the DMA-BUF mappings imported by Vulkan.
    pub(crate) fn pause_preview(&mut self) -> io::Result<()> {
        let mut kind = v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE as i32;
        ioctl(&self.video, v4l2::VIDIOC_STREAMOFF, &mut kind)?;
        self.held = None;
        Ok(())
    }

    pub(crate) fn restart_preview(&mut self) -> io::Result<()> {
        for index in 0..self.buffers.len() {
            self.queue(index as u32)?;
        }
        self.stream_on()
    }

    pub(crate) fn stream_on(&self) -> io::Result<()> {
        let mut kind = v4l2::BUF_TYPE_VIDEO_CAPTURE_MPLANE as i32;
        ioctl(&self.video, v4l2::VIDIOC_STREAMON, &mut kind)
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
        let timeout = if crate::camera::xperia()
            && drain
            && matches!(
                self.camera.id.as_str(),
                "imx563" | "imx888" | "imx650" | "imx663"
            ) {
            400
        } else {
            1000
        };
        // SAFETY: one pollfd for the video node.
        let ready = unsafe { libc::poll(&mut poll, 1, timeout) };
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
            sequence,
            lens: self.lens.as_ref(),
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

    /// Sets the exposure in lines and the analogue gain, when its codes are
    /// known; the sensor takes them a few frames later.
    pub fn expose(&self, lines: u32, gain: f32) -> io::Result<()> {
        v4l2::set(&self.sensor, cid::EXPOSURE, lines as i32)?;
        match self.camera.gain_code(gain) {
            Some(code) => v4l2::set(&self.sensor, cid::ANALOGUE_GAIN, code as i32),
            None => Ok(()),
        }
    }

    /// Set the calibrated native IMX650 focal length, in hundredths of a millimetre.
    pub fn focal_length(&self, native: i32) -> io::Result<()> {
        if self.camera.id != "imx650" || !(1022..=1450).contains(&native) {
            return Err(io::Error::other("invalid zoom request"));
        }
        let lens = self
            .lens
            .as_ref()
            .ok_or_else(|| io::Error::other("DW9841 missing"))?;
        v4l2::set(lens, 0x009a_090d, native) // V4L2_CID_ZOOM_ABSOLUTE
    }

    pub fn focus_ready(&mut self) -> io::Result<bool> {
        if !crate::camera::xperia() || self.camera.id != "imx650" {
            return Ok(true);
        }
        let Some(lens) = &self.lens else {
            return Ok(true);
        };
        match v4l2::value(lens, 0x009a_091e)? {
            // V4L2_CID_AUTO_FOCUS_STATUS
            2 => Ok(true),
            1 => Ok(false),
            _ => Err(io::Error::other("DW9841 focus position not confirmed")),
        }
    }

    /// Submit a focus goal. IMX650 continues dequeuing during movement.
    pub fn focus(&self, position: u32) -> io::Result<()> {
        match &self.lens {
            Some(lens) => v4l2::set(lens, cid::FOCUS_ABSOLUTE, position as i32),
            None => Ok(()),
        }
    }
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
