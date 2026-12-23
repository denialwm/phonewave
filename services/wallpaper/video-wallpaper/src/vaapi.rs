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
use std::path::PathBuf;
use std::ptr::null_mut;

use ffmpeg_sys_next as ff;

use crate::decoder::{Decoder, FramePlane, Picture};
use crate::mp4::{Codec, Track};

/// Frames out of the decoder at once: on screen, on its way there, and
/// decoded ahead.
const FRAMES_OUT: usize = 6;

const DRM_FORMAT_R8: u32 = u32::from_le_bytes(*b"R8  ");
const DRM_FORMAT_GR88: u32 = u32::from_le_bytes(*b"GR88");

#[link(name = "va")]
unsafe extern "C" {
    fn vaSyncSurface(display: *mut c_void, surface: c_uint) -> c_int;
}

fn check(code: c_int, what: &str) -> io::Result<c_int> {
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
    context: *mut ff::AVCodecContext,
    packet: *mut ff::AVPacket,
    /// Receives each frame before its surface takes it.
    frame: *mut ff::AVFrame,
    display: *mut c_void,
    /// The pool the surfaces belong to.
    pool: *mut u8,
    surfaces: Vec<Surface>,
    visible: [u32; 4],
    ready: VecDeque<u32>,
    /// Frames ready or with the caller.
    out: usize,
    next_sample: usize,
    scratch: Vec<u8>,
}

impl VaapiDecoder {
    /// Opens the decoder of the graphics card the compositor draws with.
    pub fn open(track: &Track, device: libc::dev_t) -> io::Result<Self> {
        let node = render_node(device)?;
        let path = CString::new(node.as_os_str().as_bytes())?;
        let codec = match track.codec {
            Codec::H264 => ff::AVCodecID::AV_CODEC_ID_H264,
            Codec::Hevc => ff::AVCodecID::AV_CODEC_ID_HEVC,
        };
        // SAFETY: each object is checked before use, and `decoder` frees
        // what was made when a later step fails.
        unsafe {
            let mut device = null_mut();
            check(
                ff::av_hwdevice_ctx_create(
                    &mut device,
                    ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
                    path.as_ptr(),
                    null_mut(),
                    0,
                ),
                &format!("VA-API on {}", node.display()),
            )?;
            let hardware = (*device).data.cast::<ff::AVHWDeviceContext>();
            let display = (*(*hardware).hwctx.cast::<ff::AVVAAPIDeviceContext>()).display;
            let codec = ff::avcodec_find_decoder(codec);
            let decoder = Self {
                context: ff::avcodec_alloc_context3(codec),
                packet: ff::av_packet_alloc(),
                frame: ff::av_frame_alloc(),
                display,
                pool: null_mut(),
                surfaces: Vec::new(),
                visible: [0; 4],
                ready: VecDeque::new(),
                out: 0,
                next_sample: 0,
                scratch: Vec::new(),
            };
            if codec.is_null()
                || decoder.context.is_null()
                || decoder.packet.is_null()
                || decoder.frame.is_null()
            {
                ff::av_buffer_unref(&mut device);
                return Err(io::Error::other("FFmpeg has no decoder for this video"));
            }
            // The context owns the device from here.
            (*decoder.context).hw_device_ctx = device;
            (*decoder.context).get_format = Some(choose_vaapi);
            (*decoder.context).extra_hw_frames = FRAMES_OUT as c_int;
            (*decoder.context).thread_count = 1;
            check(
                ff::avcodec_open2(decoder.context, codec, null_mut()),
                "open the decoder",
            )?;
            eprintln!("video-wallpaper: {} decodes with VA-API", node.display());
            Ok(decoder)
        }
    }

    /// Sends the next sample, or the end of the stream after the last one:
    /// the decoder then gives its remaining frames and starts afresh.
    fn feed(&mut self, track: &Track) -> io::Result<()> {
        // SAFETY: the packet has room for what annex_b may write, and
        // libavcodec keeps its own reference to it.
        unsafe {
            if self.next_sample == track.len() {
                check(
                    ff::avcodec_send_packet(self.context, null_mut()),
                    "end the stream",
                )?;
                return Ok(());
            }
            let index = self.next_sample;
            check(
                ff::av_new_packet(self.packet, track.bitstream_size() as c_int),
                "allocate a packet",
            )?;
            let memory =
                std::slice::from_raw_parts_mut((*self.packet).data, (*self.packet).size as usize);
            let written = track.annex_b(index, index == 0, &mut self.scratch, memory);
            let sent = written.and_then(|written| {
                ff::av_shrink_packet(self.packet, written as c_int);
                check(ff::avcodec_send_packet(self.context, self.packet), "decode")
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
                self.visible = [
                    (*frame).crop_left as u32,
                    (*frame).crop_top as u32,
                    (*frame).width as u32 - ((*frame).crop_left + (*frame).crop_right) as u32,
                    (*frame).height as u32 - ((*frame).crop_top + (*frame).crop_bottom) as u32,
                ];
            } else if pool != self.pool {
                return Err(io::Error::other(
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
        let mapped = check(
            ff::av_hwframe_map(mapping, frame, ff::AV_HWFRAME_MAP_READ as c_int),
            "export a frame",
        );
        let surface = mapped.and_then(|_| {
            let drm = &*(*mapping).data[0].cast::<ff::AVDRMFrameDescriptor>();
            let plane = |format: u32| {
                drm.layers[..drm.nb_layers as usize]
                    .iter()
                    .find(|layer| layer.format == format && layer.nb_planes == 1)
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
                planes: [plane(DRM_FORMAT_R8)?, plane(DRM_FORMAT_GR88)?],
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
    fn advance(&mut self, track: &Track) -> io::Result<()> {
        while self.out < FRAMES_OUT {
            // SAFETY: an open context and an empty frame.
            let code = unsafe { ff::avcodec_receive_frame(self.context, self.frame) };
            if code == ff::AVERROR(libc::EAGAIN) {
                self.feed(track)?;
            } else if code == ff::AVERROR_EOF {
                // SAFETY: an open context.
                unsafe { ff::avcodec_flush_buffers(self.context) };
                self.next_sample = 0;
            } else {
                check(code, "decode")?;
                let index = self.keep_frame()?;
                self.ready.push_back(index);
                self.out += 1;
            }
        }
        Ok(())
    }

    fn next_frame(&mut self) -> io::Result<Option<u32>> {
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
