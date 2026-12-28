//! A VA-API decoder, as desktop graphics cards have, driven through
//! FFmpeg's libavcodec, which reads the stream and keeps the reference
//! frames. Each surface of the decoder's pool is exported once as a DMA-BUF,
//! so a frame reaches the compositor as the decoder wrote it.

use std::collections::VecDeque;
use std::ffi::{CStr, CString, c_int, c_uint, c_void};
use std::fs;
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;

use ffmpeg_sys_next as ff;

use crate::decoder::{Decoder, FramePlane, Picture};
use crate::mp4::{CONSTRAINED_BASELINE, Codec, Color, Matrix, Track};
use crate::nv12::Nv12;
use crate::refusal::Refusal;

const DRM_FORMAT_R8: u32 = u32::from_le_bytes(*b"R8  ");
const DRM_FORMAT_GR88: u32 = u32::from_le_bytes(*b"GR88");
/// What NVIDIA's driver calls the same bytes.
const DRM_FORMAT_RG88: u32 = u32::from_le_bytes(*b"RG88");

/// libva's `VAConfigAttrib`.
#[repr(C)]
struct ConfigAttribute {
    kind: c_int,
    value: c_uint,
}

const VA_ENTRYPOINT_VLD: c_int = 1;
const VA_ATTRIB_RT_FORMAT: c_int = 0;
const VA_ATTRIB_MAX_WIDTH: c_int = 18;
const VA_ATTRIB_MAX_HEIGHT: c_int = 19;
const VA_ATTRIB_NOT_SUPPORTED: c_uint = 0x8000_0000;
const VA_RT_FORMAT_YUV420: c_uint = 1;

#[link(name = "va")]
unsafe extern "C" {
    fn vaSyncSurface(display: *mut c_void, surface: c_uint) -> c_int;
    fn vaGetConfigAttributes(
        display: *mut c_void,
        profile: c_int,
        entrypoint: c_int,
        attributes: *mut ConfigAttribute,
        count: c_int,
    ) -> c_int;
}

fn checked(code: c_int, what: &str) -> io::Result<c_int> {
    if code >= 0 {
        return Ok(code);
    }
    let mut text = [0; 128];
    // SAFETY: writes at most the buffer's length, NUL included.
    let message = unsafe {
        ff::av_strerror(code, text.as_mut_ptr(), text.len());
        CStr::from_ptr(text.as_ptr()).to_string_lossy()
    };
    Err(io::Error::other(format!("{what}: {message}")))
}

/// The render node of the graphics card `device` belongs to.
fn render_node(device: libc::dev_t) -> io::Result<PathBuf> {
    let drm = format!(
        "/sys/dev/char/{}:{}/device/drm",
        libc::major(device),
        libc::minor(device)
    );
    fs::read_dir(&drm)?
        .filter_map(|entry| Some(entry.ok()?.file_name()))
        .find(|name| name.as_bytes().starts_with(b"renderD"))
        .map(|name| PathBuf::from("/dev/dri").join(name))
        .ok_or_else(|| io::Error::other(format!("{drm}: no render node")))
}

/// The render nodes to look for a decoder on: the one of `device`, or
/// without it every one there is.
fn render_nodes(device: Option<libc::dev_t>) -> io::Result<Vec<PathBuf>> {
    if let Some(device) = device {
        return Ok(vec![render_node(device)?]);
    }
    let mut nodes: Vec<_> = fs::read_dir("/dev/dri")?
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.as_bytes().starts_with(b"renderD"))
        })
        .collect();
    nodes.sort();
    Ok(nodes)
}

/// A VA-API device of FFmpeg's, on one render node.
struct Device(*mut ff::AVBufferRef);

impl Device {
    fn open(node: &Path) -> io::Result<Self> {
        let path = CString::new(node.as_os_str().as_bytes())?;
        let mut device = null_mut();
        // SAFETY: a valid path; the device is made or the call fails.
        checked(
            unsafe {
                ff::av_hwdevice_ctx_create(
                    &mut device,
                    ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
                    path.as_ptr(),
                    null_mut(),
                    0,
                )
            },
            &format!("VA-API on {}", node.display()),
        )?;
        Ok(Self(device))
    }

    fn display(&self) -> *mut c_void {
        // SAFETY: a VA-API device's context is these structures.
        unsafe {
            let hardware = (*self.0).data.cast::<ff::AVHWDeviceContext>();
            (*(*hardware).hwctx.cast::<ff::AVVAAPIDeviceContext>()).display
        }
    }

    /// Whether the card decodes `track`'s profile; refuses its size.
    fn takes(&self, track: &Track) -> Result<bool, Refusal> {
        // libva's numbers. An 8-bit stream may call itself Main 10.
        let profiles: &[c_int] = match (track.codec, track.profile) {
            (Codec::H264, Some(CONSTRAINED_BASELINE)) => &[13],
            (Codec::H264, Some(77)) => &[6],
            // Plain Baseline adds what cameras never use.
            (Codec::H264, Some(66)) => &[13, 6],
            (Codec::H264, _) => &[7],
            (Codec::Hevc, Some(2)) => &[18],
            (Codec::Hevc, _) => &[17],
        };
        for &profile in profiles {
            let mut attributes = [
                VA_ATTRIB_RT_FORMAT,
                VA_ATTRIB_MAX_WIDTH,
                VA_ATTRIB_MAX_HEIGHT,
            ]
            .map(|kind| ConfigAttribute { kind, value: 0 });
            // SAFETY: an open display and three attributes to fill in.
            let status = unsafe {
                vaGetConfigAttributes(
                    self.display(),
                    profile,
                    VA_ENTRYPOINT_VLD,
                    attributes.as_mut_ptr(),
                    attributes.len() as c_int,
                )
            };
            let [formats, width, height] = attributes.map(|attribute| attribute.value);
            if status != 0
                || formats & VA_ATTRIB_NOT_SUPPORTED != 0
                || formats & VA_RT_FORMAT_YUV420 == 0
            {
                continue;
            }
            let over = |size: u32, most: c_uint| {
                most != 0 && most & VA_ATTRIB_NOT_SUPPORTED == 0 && size > most
            };
            if over(track.width, width) || over(track.height, height) {
                let (width, height) = track.upright_size();
                return Err(Refusal::TooLarge(width, height));
            }
            return Ok(true);
        }
        Ok(false)
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: our own reference, or null once it was given away.
        unsafe { ff::av_buffer_unref(&mut self.0) };
    }
}

/// The first of the cards to look on that decodes `track`; None when none
/// does, or the reason when one is only too small for it.
fn find_device(
    track: &Track,
    device: Option<libc::dev_t>,
) -> Result<Option<(PathBuf, Device)>, Refusal> {
    let mut refusal = None;
    for node in render_nodes(device).unwrap_or_default() {
        let Ok(device) = Device::open(&node) else {
            continue;
        };
        match device.takes(track) {
            Ok(true) => return Ok(Some((node, device))),
            Ok(false) => {}
            Err(error) => refusal = Some(error),
        }
    }
    refusal.map_or(Ok(None), Err)
}

/// Whether the card the compositor draws with, or without a compositor any
/// card, decodes `track`, by what it says of itself.
pub fn check(track: &Track, device: Option<libc::dev_t>) -> Result<bool, Refusal> {
    find_device(track, device).map(|found| found.is_some())
}

/// Keeps FFmpeg's and the driver's own words off the terminal.
pub fn quiet() {
    // SAFETY: sets a number.
    unsafe { ff::av_log_set_level(ff::AV_LOG_QUIET) };
}

/// Takes VA-API surfaces, or nothing: decoding on the CPU is no fallback
/// for a wallpaper.
unsafe extern "C" fn choose_vaapi(
    _: *mut ff::AVCodecContext,
    mut formats: *const ff::AVPixelFormat,
) -> ff::AVPixelFormat {
    // SAFETY: the list ends with NONE.
    unsafe {
        while *formats != ff::AVPixelFormat::AV_PIX_FMT_NONE {
            if *formats == ff::AVPixelFormat::AV_PIX_FMT_VAAPI {
                return *formats;
            }
            formats = formats.add(1);
        }
    }
    ff::AVPixelFormat::AV_PIX_FMT_NONE
}

/// A surface of the decoder's pool and its export.
struct Surface {
    id: c_uint,
    objects: Vec<OwnedFd>,
    /// Object index, offset and stride of the luma and chroma planes.
    planes: [(usize, u32, u32); 2],
    modifier: u64,
    /// Holds the surface while the frame is out; empty otherwise.
    frame: *mut ff::AVFrame,
}

pub struct VaapiDecoder {
    node: PathBuf,
    context: *mut ff::AVCodecContext,
    packet: *mut ff::AVPacket,
    /// Receives each frame before its surface takes it.
    frame: *mut ff::AVFrame,
    display: *mut c_void,
    /// The pool the surfaces belong to.
    pool: *mut u8,
    surfaces: Vec<Surface>,
    visible: [u32; 4],
    color: Color,
    ready: VecDeque<u32>,
    /// Frames ready or with the caller, and how many may be.
    out: usize,
    frames_out: usize,
    next_sample: usize,
    scratch: Vec<u8>,
}

impl VaapiDecoder {
    /// Opens the decoder of the graphics card the compositor draws with, to
    /// keep `frames_out` frames out of it at once. None when no card takes
    /// the video.
    pub fn open(
        track: &Track,
        device: Option<libc::dev_t>,
        frames_out: usize,
    ) -> io::Result<Option<Self>> {
        let Some((node, mut device)) = find_device(track, device)? else {
            return Ok(None);
        };
        let codec = match track.codec {
            Codec::H264 => ff::AVCodecID::AV_CODEC_ID_H264,
            Codec::Hevc => ff::AVCodecID::AV_CODEC_ID_HEVC,
        };
        // SAFETY: each object is checked before use, and `decoder` frees
        // what was made when a later step fails.
        unsafe {
            let codec = ff::avcodec_find_decoder(codec);
            let decoder = Self {
                node,
                context: ff::avcodec_alloc_context3(codec),
                packet: ff::av_packet_alloc(),
                frame: ff::av_frame_alloc(),
                display: device.display(),
                pool: null_mut(),
                surfaces: Vec::new(),
                visible: [0; 4],
                color: Color::default(),
                ready: VecDeque::new(),
                out: 0,
                frames_out,
                next_sample: track.range().start,
                scratch: Vec::new(),
            };
            if codec.is_null()
                || decoder.context.is_null()
                || decoder.packet.is_null()
                || decoder.frame.is_null()
            {
                return Err(io::Error::other("FFmpeg has no decoder for this video"));
            }
            // The context owns the device from here.
            (*decoder.context).hw_device_ctx = std::mem::replace(&mut device.0, null_mut());
            (*decoder.context).get_format = Some(choose_vaapi);
            (*decoder.context).extra_hw_frames = frames_out as c_int;
            (*decoder.context).thread_count = 1;
            // What `takes` found fit for the profile, also under another's
            // name.
            (*decoder.context).hwaccel_flags |= ff::AV_HWACCEL_FLAG_ALLOW_PROFILE_MISMATCH as c_int;
            checked(
                ff::avcodec_open2(decoder.context, codec, null_mut()),
                "open the decoder",
            )?;
            Ok(Some(decoder))
        }
    }

    /// Sends the next sample, or the end of the stream after the last one:
    /// the decoder then gives its remaining frames and starts afresh.
    fn feed(&mut self, track: &Track) -> io::Result<()> {
        // SAFETY: the packet has room for what annex_b may write, and
        // libavcodec keeps its own reference to it.
        let range = track.range();
        unsafe {
            if self.next_sample == range.end {
                checked(
                    ff::avcodec_send_packet(self.context, null_mut()),
                    "end the stream",
                )?;
                return Ok(());
            }
            let index = self.next_sample;
            checked(
                ff::av_new_packet(self.packet, track.bitstream_size() as c_int),
                "allocate a packet",
            )?;
            let memory =
                std::slice::from_raw_parts_mut((*self.packet).data, (*self.packet).size as usize);
            let written = track.annex_b(index, index == range.start, &mut self.scratch, memory);
            let sent = written.and_then(|written| {
                ff::av_shrink_packet(self.packet, written as c_int);
                // Its picture comes back with this.
                (*self.packet).pts = index as i64;
                checked(ff::avcodec_send_packet(self.context, self.packet), "decode")
            });
            ff::av_packet_unref(self.packet);
            sent?;
        }
        self.next_sample += 1;
        Ok(())
    }

    /// Puts the frame just received in its surface's slot and returns the
    /// slot's index, exporting the surface the first time.
    fn keep_frame(&mut self) -> io::Result<u32> {
        // SAFETY: a frame libavcodec just returned.
        unsafe {
            let frame = self.frame;
            if (*frame).format != ff::AVPixelFormat::AV_PIX_FMT_VAAPI as c_int {
                return Err(io::Error::other("the card does not decode this video"));
            }
            let pool = (*(*frame).hw_frames_ctx).data;
            if self.pool.is_null() {
                let format = (*pool.cast::<ff::AVHWFramesContext>()).sw_format;
                if format != ff::AVPixelFormat::AV_PIX_FMT_NV12 {
                    return Err(io::Error::other("only 8-bit 4:2:0 video is handled"));
                }
                self.pool = pool;
                self.color = frame_color(&*frame);
                self.visible = [
                    (*frame).crop_left as u32,
                    (*frame).crop_top as u32,
                    (*frame).width as u32 - ((*frame).crop_left + (*frame).crop_right) as u32,
                    (*frame).height as u32 - ((*frame).crop_top + (*frame).crop_bottom) as u32,
                ];
            } else if pool != self.pool {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the video changed size, which is not handled",
                ));
            }
            let id = (*frame).data[3] as usize as c_uint;
            // The first frame that shows is a finished one.
            if vaSyncSurface(self.display, id) != 0 {
                return Err(io::Error::other("the decoder failed on a frame"));
            }
            let index = match self.surfaces.iter().position(|surface| surface.id == id) {
                Some(index) => index,
                None => {
                    let surface = export(frame, id)?;
                    self.surfaces.push(surface);
                    self.surfaces.len() - 1
                }
            };
            ff::av_frame_move_ref(self.surfaces[index].frame, frame);
            Ok(index as u32)
        }
    }
}

/// What the stream says of its colors.
fn frame_color(frame: &ff::AVFrame) -> Color {
    use ff::{AVColorRange, AVColorSpace};
    Color {
        matrix: match frame.colorspace {
            AVColorSpace::AVCOL_SPC_BT709 => Some(Matrix::Bt709),
            AVColorSpace::AVCOL_SPC_BT470BG | AVColorSpace::AVCOL_SPC_SMPTE170M => {
                Some(Matrix::Bt601)
            }
            AVColorSpace::AVCOL_SPC_BT2020_NCL => Some(Matrix::Bt2020),
            _ => None,
        },
        full_range: match frame.color_range {
            AVColorRange::AVCOL_RANGE_JPEG => Some(true),
            AVColorRange::AVCOL_RANGE_MPEG => Some(false),
            _ => None,
        },
    }
}

/// Exports the surface of `frame` as DMA-BUFs.
///
/// # Safety
/// `frame` holds a VA-API surface.
unsafe fn export(frame: *mut ff::AVFrame, id: c_uint) -> io::Result<Surface> {
    // SAFETY: the mapping owns the descriptors it describes until freed, so
    // they are duplicated first.
    unsafe {
        let mut mapping = ff::av_frame_alloc();
        if mapping.is_null() {
            return Err(io::ErrorKind::OutOfMemory.into());
        }
        (*mapping).format = ff::AVPixelFormat::AV_PIX_FMT_DRM_PRIME as c_int;
        let mapped = checked(
            ff::av_hwframe_map(mapping, frame, ff::AV_HWFRAME_MAP_READ as c_int),
            "export a frame",
        );
        let surface = mapped.and_then(|_| {
            let drm = &*(*mapping).data[0].cast::<ff::AVDRMFrameDescriptor>();
            let plane = |formats: &[u32]| {
                drm.layers[..drm.nb_layers as usize]
                    .iter()
                    .find(|layer| formats.contains(&layer.format) && layer.nb_planes == 1)
                    .map(|layer| layer.planes[0])
                    .map(|plane| {
                        (
                            plane.object_index as usize,
                            plane.offset as u32,
                            plane.pitch as u32,
                        )
                    })
                    .ok_or_else(|| io::Error::other("the card exports no plain NV12 planes"))
            };
            let objects = &drm.objects[..drm.nb_objects as usize];
            let modifier = objects
                .first()
                .ok_or_else(|| io::Error::other("the card exported nothing"))?
                .format_modifier;
            Ok(Surface {
                id,
                planes: [
                    plane(&[DRM_FORMAT_R8])?,
                    plane(&[DRM_FORMAT_GR88, DRM_FORMAT_RG88])?,
                ],
                modifier,
                objects: objects
                    .iter()
                    .map(|object| BorrowedFd::borrow_raw(object.fd).try_clone_to_owned())
                    .collect::<io::Result<_>>()?,
                frame: ff::av_frame_alloc(),
            })
        });
        ff::av_frame_free(&mut mapping);
        surface
    }
}

impl Decoder for VaapiDecoder {
    fn describe(&self) -> String {
        format!("{} decodes with VA-API", self.node.display())
    }

    fn advance(&mut self, track: &Track) -> io::Result<()> {
        while self.out < self.frames_out {
            // SAFETY: an open context and an empty frame.
            let code = unsafe { ff::avcodec_receive_frame(self.context, self.frame) };
            if code == ff::AVERROR(libc::EAGAIN) {
                self.feed(track)?;
            } else if code == ff::AVERROR_EOF {
                // SAFETY: an open context.
                unsafe { ff::avcodec_flush_buffers(self.context) };
                self.next_sample = track.range().start;
            } else {
                checked(code, "decode")?;
                // SAFETY: the frame just received.
                let sample = unsafe { (*self.frame).pts };
                if sample >= 0 && !track.shows(sample as usize) {
                    // It only helped decode others.
                    // SAFETY: as above.
                    unsafe { ff::av_frame_unref(self.frame) };
                    continue;
                }
                let index = self.keep_frame()?;
                self.ready.push_back(index);
                self.out += 1;
            }
        }
        Ok(())
    }

    fn next_frame(&mut self, _: &Track) -> io::Result<Option<u32>> {
        Ok(self.ready.pop_front())
    }

    fn picture(&self, index: u32) -> Picture<'_> {
        let surface = &self.surfaces[index as usize];
        Picture {
            planes: surface.planes.map(|(object, offset, stride)| FramePlane {
                fd: surface.objects[object].as_fd(),
                offset,
                stride,
            }),
            modifier: Some(surface.modifier),
            visible: self.visible,
            color: self.color,
        }
    }

    /// The driver untiles the surface.
    fn read(&self, index: u32) -> io::Result<Nv12> {
        // SAFETY: the surface's own frame holds it, and the copy's planes
        // are as large as its strides and height say.
        unsafe {
            let mut copy = ff::av_frame_alloc();
            if copy.is_null() {
                return Err(io::ErrorKind::OutOfMemory.into());
            }
            (*copy).format = ff::AVPixelFormat::AV_PIX_FMT_NV12 as c_int;
            let frame = self.surfaces[index as usize].frame;
            let picture = checked(ff::av_hwframe_transfer_data(copy, frame, 0), "read a frame")
                .and_then(|_| {
                    let [luma, chroma] = [0, 1].map(|plane| {
                        let stride = (*copy).linesize[plane].max(0) as usize;
                        let rows = ((*copy).height as usize).div_ceil(plane + 1);
                        (
                            std::slice::from_raw_parts((*copy).data[plane], stride * rows),
                            stride,
                        )
                    });
                    Nv12::copy(
                        [luma.0, chroma.0],
                        [luma.1, chroma.1],
                        self.visible,
                        self.color,
                    )
                });
            ff::av_frame_free(&mut copy);
            picture
        }
    }

    fn release(&mut self, index: u32) -> io::Result<()> {
        // SAFETY: the surface's own frame.
        unsafe { ff::av_frame_unref(self.surfaces[index as usize].frame) };
        self.out -= 1;
        Ok(())
    }

    fn poll(&self) -> Option<libc::pollfd> {
        None
    }
}

impl Drop for VaapiDecoder {
    fn drop(&mut self) {
        // SAFETY: frees our own objects, frames before their pool. Each call
        // takes a null pointer.
        unsafe {
            for surface in &mut self.surfaces {
                ff::av_frame_free(&mut surface.frame);
            }
            ff::av_frame_free(&mut self.frame);
            ff::av_packet_free(&mut self.packet);
            ff::avcodec_free_context(&mut self.context);
        }
    }
}
