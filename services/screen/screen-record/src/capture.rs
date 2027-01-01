//! Captures a Denial output into ffmpeg without reading full-resolution
//! frames on the CPU.
//!
//! Frames arrive through `ext-image-copy-capture-v1` in DMA-BUFs, so Denial
//! only blits on the GPU. Each frame is box-filtered down to the target size
//! on the GPU and written at a constant rate timed by Denial's presentation
//! timestamps. With a hardware encoder the GPU draws NV12 straight into the
//! encoder's buffers and ffmpeg only muxes its H.264; without one, frames are
//! read back at the target size and ffmpeg encodes them.
//!
//! `--size` is the shorter side of the recording, so 720 means 720p on a
//! landscape or portrait output.
//! SIGINT or SIGTERM stops capture; ffmpeg then finishes the file.

use std::error::Error;
use std::ffi::c_void;
use std::fs::File;
use std::io::Write;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::JoinHandle;
use std::time::Duration;

use gbm::{AsRaw, BufferObject, BufferObjectFlags, Format, Modifier};
use glow::HasContext;
use khronos_egl as egl;
use wayland_client::backend::WaylandError;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_buffer, wl_output, wl_registry};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
use wayland_protocols::ext::image_capture_source::v1::client::{
    ext_image_capture_source_v1, ext_output_image_capture_source_manager_v1,
};
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_frame_v1 as frame_v1, ext_image_copy_capture_manager_v1,
    ext_image_copy_capture_session_v1 as session_v1,
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1, zwp_linux_dmabuf_v1,
};

use crate::v4l2;

const RENDER_NODE: &str = "/dev/dri/renderD128";
const XRGB8888: u32 = u32::from_le_bytes(*b"XR24");
const R8: u32 = u32::from_le_bytes(*b"R8  ");
const GR88: u32 = u32::from_le_bytes(*b"GR88");
/// How often a stopped capture asks Denial again whether the output is on.
const RETRY: Duration = Duration::from_millis(250);
/// How far the repeats of a still screen stay behind the clock, so a frame
/// still on its way from Denial finds its tick unwritten.
const REPEAT_DELAY: Duration = Duration::from_millis(50);

const EGL_PLATFORM_GBM_KHR: egl::Enum = 0x31D7;
const EGL_LINUX_DMA_BUF_EXT: egl::Enum = 0x3270;
const EGL_LINUX_DRM_FOURCC_EXT: egl::Attrib = 0x3271;
/// (fd, offset, pitch, modifier lo, modifier hi) attributes of planes 0 to 3.
const EGL_PLANE_ATTRIBUTES: [[egl::Attrib; 5]; 4] = [
    [0x3272, 0x3273, 0x3274, 0x3443, 0x3444],
    [0x3275, 0x3276, 0x3277, 0x3445, 0x3446],
    [0x3278, 0x3279, 0x327A, 0x3447, 0x3448],
    [0x3440, 0x3441, 0x3442, 0x3449, 0x344A],
];

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn request_stop(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

#[derive(Default)]
struct Constraints {
    size: Option<(u32, u32)>,
    modifiers: Vec<u64>,
}

enum FrameResult {
    Ready(Option<u64>),
    Failed(WEnum<frame_v1::FailureReason>),
}

#[derive(Default)]
struct State {
    pending: Constraints,
    constraints: Option<Constraints>,
    constraints_changed: bool,
    stopped: bool,
    presented: Option<u64>,
    frame: Option<FrameResult>,
}

pub struct Options {
    pub size: u32,
    pub fps: u32,
    /// A hardware H.264 encoder, used when it opens.
    pub hardware: Option<Hardware>,
    /// ffmpeg arguments that encode raw frames when no hardware encoder is
    /// used.
    pub codec: Vec<String>,
    /// ffmpeg output arguments.
    pub ffmpeg: Vec<String>,
}

pub struct Hardware {
    pub device: PathBuf,
    pub bitrate: u32,
}

/// `[--size N] [--fps N] -- <ffmpeg output arguments>`.
pub fn parse_options(mut args: impl Iterator<Item = String>) -> Result<Options, Box<dyn Error>> {
    let mut options = Options {
        size: 720,
        fps: 60,
        hardware: None,
        codec: Vec::new(),
        ffmpeg: Vec::new(),
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--size" => options.size = args.next().ok_or("--size needs a value")?.parse()?,
            "--fps" => options.fps = args.next().ok_or("--fps needs a value")?.parse()?,
            "--" => {
                options.ffmpeg = args.collect();
                break;
            }
            _ => return Err(format!("unknown argument {arg}").into()),
        }
    }
    if options.ffmpeg.is_empty() || options.fps == 0 || options.size < 2 {
        return Err(
            "usage: screen-record capture [--size N] [--fps N] -- <ffmpeg output arguments>".into(),
        );
    }
    Ok(options)
}

fn monotonic_ns() -> u64 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is a valid timespec for the kernel to fill.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    now.tv_sec as u64 * 1_000_000_000 + now.tv_nsec as u64
}

/// Where a picture lies in the recording's frame, in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Area {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

impl Area {
    /// The largest area in the middle of `frame` that keeps the proportions
    /// of a `source` capture. The frame was made for `screen`, so a capture
    /// of that shape fills it, also where rounding or the encoder made the
    /// frame a few pixels wider or taller. Every number is even, as NV12 has
    /// one chroma sample for two by two pixels.
    fn fit(source: (u32, u32), screen: (u32, u32), frame: (u32, u32)) -> Self {
        let across = u64::from(source.0) * u64::from(screen.1);
        let down = u64::from(source.1) * u64::from(screen.0);
        let side = |frame: u32, share: u64| {
            ((u64::from(frame) * share / across.max(down)) as u32 + 1) & !1
        };
        let (width, height) = (side(frame.0, across), side(frame.1, down));
        Self {
            x: ((frame.0 - width) / 2) & !1,
            y: ((frame.1 - height) / 2) & !1,
            width,
            height,
        }
    }
}

/// One capture target: a GBM allocation shared with Denial as a wl_buffer
/// and sampled here through an EGLImage.
struct CaptureBuffer {
    wl_buffer: wl_buffer::WlBuffer,
    image: egl::Image,
    texture: glow::Texture,
    /// Where the recording shows it.
    area: Area,
    _bo: BufferObject<()>,
}

/// Where scaled frames are drawn: one framebuffer read back into memory, or
/// the hardware encoder's NV12 buffers.
enum Targets {
    Readback(glow::Framebuffer),
    Nv12(Vec<Nv12Target>),
}

/// One encoder buffer: framebuffers on its luma plane and on its
/// interleaved chroma plane.
struct Nv12Target {
    luma: glow::Framebuffer,
    chroma: glow::Framebuffer,
}

/// A frame on its way to the encoder: read-back pixels, or the index of an
/// encoder buffer drawn on the GPU.
enum Image {
    Pixels(Vec<u8>),
    Slot(usize),
}

struct Gpu {
    egl: egl::DynamicInstance<egl::EGL1_5>,
    display: egl::Display,
    gl: glow::Context,
    image_target_texture: extern "system" fn(u32, *const c_void),
    gbm: gbm::Device<File>,
    tap_offset: glow::UniformLocation,
    conversion: glow::UniformLocation,
    /// The size of the screen the recording was made for.
    screen: (u32, u32),
    width: u32,
    height: u32,
    targets: Targets,
}

const VERTEX_SHADER: &str = r#"#version 300 es
out highp vec2 uv;
void main() {
    vec2 p = vec2(float((gl_VertexID & 1) << 2), float((gl_VertexID & 2) << 1));
    uv = p * 0.5;
    gl_Position = vec4(p - 1.0, 0.0, 1.0);
}
"#;

// Four bilinear taps a quarter output pixel from the centre average a
// footprint about one output pixel wide, which keeps small text legible
// at a 3x reduction where a single tap would alias. `conversion` turns the
// average into the target's channels.
const FRAGMENT_SHADER: &str = r#"#version 300 es
precision highp float;
uniform sampler2D source;
uniform vec2 tap_offset;
uniform mat4 conversion;
in vec2 uv;
out vec4 colour;
void main() {
    vec3 sum = texture(source, uv + vec2(-tap_offset.x, -tap_offset.y)).rgb
             + texture(source, uv + vec2(tap_offset.x, -tap_offset.y)).rgb
             + texture(source, uv + vec2(-tap_offset.x, tap_offset.y)).rgb
             + texture(source, uv + vec2(tap_offset.x, tap_offset.y)).rgb;
    colour = conversion * vec4(sum * 0.25, 1.0);
}
"#;

/// Row-major conversions of (R, G, B, 1).
const RGB: [f32; 16] = [
    1.0, 0.0, 0.0, 0.0, //
    0.0, 1.0, 0.0, 0.0, //
    0.0, 0.0, 1.0, 0.0, //
    0.0, 0.0, 0.0, 1.0,
];
const KR: f32 = 0.2126;
const KB: f32 = 0.0722;
const KG: f32 = 1.0 - KR - KB;
/// Limited-range BT.709, the colour the encoder signals.
const LUMA_SCALE: f32 = 219.0 / 255.0;
const CHROMA_SCALE: f32 = 224.0 / 255.0;
const LUMA_BLACK: f32 = 16.0 / 255.0;
const CHROMA_ZERO: f32 = 128.0 / 255.0;
const LUMA: [f32; 16] = [
    KR * LUMA_SCALE,
    KG * LUMA_SCALE,
    KB * LUMA_SCALE,
    LUMA_BLACK, //
    0.0,
    0.0,
    0.0,
    0.0, //
    0.0,
    0.0,
    0.0,
    0.0, //
    0.0,
    0.0,
    0.0,
    1.0,
];
/// Cb into red and Cr into green: NV12's chroma bytes in GR88 order.
const CHROMA: [f32; 16] = [
    -KR / (2.0 - 2.0 * KB) * CHROMA_SCALE,
    -KG / (2.0 - 2.0 * KB) * CHROMA_SCALE,
    0.5 * CHROMA_SCALE,
    CHROMA_ZERO,
    0.5 * CHROMA_SCALE,
    -KG / (2.0 - 2.0 * KR) * CHROMA_SCALE,
    -KB / (2.0 - 2.0 * KR) * CHROMA_SCALE,
    CHROMA_ZERO,
    0.0,
    0.0,
    0.0,
    0.0, //
    0.0,
    0.0,
    0.0,
    1.0,
];

impl Gpu {
    /// A GPU that scales captures of `screen` to `width`x`height`, into the
    /// encoder buffers in `nv12` or else into a framebuffer it reads back.
    fn new(
        node: &str,
        screen: (u32, u32),
        width: u32,
        height: u32,
        nv12: Option<(&[OwnedFd], v4l2::Layout)>,
    ) -> Result<Self, Box<dyn Error>> {
        let node = File::options().read(true).write(true).open(node)?;
        let gbm = gbm::Device::new(node)?;
        // SAFETY: loads the system EGL library; all later calls go through it.
        let egl = unsafe { egl::DynamicInstance::<egl::EGL1_5>::load_required()? };
        // SAFETY: the GBM device outlives this display (both live in `Gpu`).
        let display = unsafe {
            egl.get_platform_display(
                EGL_PLATFORM_GBM_KHR,
                gbm.as_raw() as *mut c_void,
                &[egl::ATTRIB_NONE],
            )?
        };
        egl.initialize(display)?;
        egl.bind_api(egl::OPENGL_ES_API)?;
        // EGL_KHR_no_config_context and EGL_KHR_surfaceless_context: all
        // rendering goes to framebuffer objects.
        // SAFETY: a null config is EGL_NO_CONFIG_KHR.
        let config = unsafe { egl::Config::from_ptr(std::ptr::null_mut()) };
        let context = egl.create_context(
            display,
            config,
            None,
            &[egl::CONTEXT_MAJOR_VERSION, 3, egl::NONE],
        )?;
        egl.make_current(display, None, None, Some(context))?;
        // SAFETY: the context is current and the loader returns its entry points.
        let gl = unsafe {
            glow::Context::from_loader_function(|name| {
                egl.get_proc_address(name)
                    .map_or(std::ptr::null(), |function| function as *const c_void)
            })
        };
        let image_target_texture = egl
            .get_proc_address("glEGLImageTargetTexture2DOES")
            .ok_or("glEGLImageTargetTexture2DOES is unavailable")?;
        // SAFETY: the extension entry point has this GLES signature.
        let image_target_texture: extern "system" fn(u32, *const c_void) =
            unsafe { std::mem::transmute(image_target_texture) };

        // SAFETY: the context is current; every object belongs to it.
        let (tap_offset, conversion, readback) = unsafe {
            let program = gl.create_program()?;
            for (kind, source) in [
                (glow::VERTEX_SHADER, VERTEX_SHADER),
                (glow::FRAGMENT_SHADER, FRAGMENT_SHADER),
            ] {
                let shader = gl.create_shader(kind)?;
                gl.shader_source(shader, source);
                gl.compile_shader(shader);
                if !gl.get_shader_compile_status(shader) {
                    return Err(gl.get_shader_info_log(shader).into());
                }
                gl.attach_shader(program, shader);
                gl.delete_shader(shader);
            }
            gl.link_program(program);
            if !gl.get_program_link_status(program) {
                return Err(gl.get_program_info_log(program).into());
            }
            gl.use_program(Some(program));
            let tap_offset = gl
                .get_uniform_location(program, "tap_offset")
                .ok_or("tap_offset uniform missing")?;
            let conversion = gl
                .get_uniform_location(program, "conversion")
                .ok_or("conversion uniform missing")?;
            gl.bind_vertex_array(Some(gl.create_vertex_array()?));
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
            // The program and vertex array stay bound for the context's
            // lifetime.
            let readback = if nv12.is_none() {
                let target = gl.create_renderbuffer()?;
                gl.bind_renderbuffer(glow::RENDERBUFFER, Some(target));
                gl.renderbuffer_storage(
                    glow::RENDERBUFFER,
                    glow::RGBA8,
                    width as i32,
                    height as i32,
                );
                let framebuffer = gl.create_framebuffer()?;
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
                gl.framebuffer_renderbuffer(
                    glow::FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    glow::RENDERBUFFER,
                    Some(target),
                );
                if gl.check_framebuffer_status(glow::FRAMEBUFFER) != glow::FRAMEBUFFER_COMPLETE {
                    return Err("output framebuffer is incomplete".into());
                }
                Some(framebuffer)
            } else {
                None
            };
            (tap_offset, conversion, readback)
        };
        let mut gpu = Self {
            egl,
            display,
            gl,
            image_target_texture,
            gbm,
            tap_offset,
            conversion,
            screen,
            width,
            height,
            targets: Targets::Nv12(Vec::new()),
        };
        gpu.targets = match (readback, nv12) {
            (Some(framebuffer), _) => Targets::Readback(framebuffer),
            (None, Some((buffers, layout))) => Targets::Nv12(
                buffers
                    .iter()
                    .map(|fd| gpu.nv12_target(fd, layout))
                    .collect::<Result<_, _>>()?,
            ),
            (None, None) => unreachable!("a readback target exists without NV12 buffers"),
        };
        Ok(gpu)
    }

    /// Imports a DMA-BUF image as a texture.
    fn import(
        &self,
        attributes: &[egl::Attrib],
    ) -> Result<(egl::Image, glow::Texture), Box<dyn Error>> {
        // SAFETY: EGL dups the plane fds; null context and buffer are what
        // EGL_LINUX_DMA_BUF_EXT requires.
        let image = self.egl.create_image(
            self.display,
            unsafe { egl::Context::from_ptr(egl::NO_CONTEXT) },
            EGL_LINUX_DMA_BUF_EXT,
            unsafe { egl::ClientBuffer::from_ptr(std::ptr::null_mut()) },
            attributes,
        )?;
        // SAFETY: the context is current and `image` is a live EGLImage.
        let texture = unsafe {
            let texture = self.gl.create_texture()?;
            self.gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            for (parameter, value) in [
                (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
                (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            ] {
                self.gl
                    .tex_parameter_i32(glow::TEXTURE_2D, parameter, value as i32);
            }
            (self.image_target_texture)(glow::TEXTURE_2D, image.as_ptr());
            if self.gl.get_error() != glow::NO_ERROR {
                let _ = self.egl.destroy_image(self.display, image);
                return Err("could not bind a DMA-BUF image as a texture".into());
            }
            texture
        };
        Ok((image, texture))
    }

    fn nv12_target(
        &self,
        fd: &OwnedFd,
        layout: v4l2::Layout,
    ) -> Result<Nv12Target, Box<dyn Error>> {
        let plane = |format: u32, width: u32, height: u32, offset: u32| {
            let [fd_key, offset_key, pitch_key, low_key, high_key] = EGL_PLANE_ATTRIBUTES[0];
            let (_, texture) = self.import(&[
                egl::WIDTH as egl::Attrib,
                width as egl::Attrib,
                egl::HEIGHT as egl::Attrib,
                height as egl::Attrib,
                EGL_LINUX_DRM_FOURCC_EXT,
                format as egl::Attrib,
                fd_key,
                fd.as_raw_fd() as egl::Attrib,
                offset_key,
                offset as egl::Attrib,
                pitch_key,
                layout.stride as egl::Attrib,
                // DRM_FORMAT_MOD_LINEAR
                low_key,
                0,
                high_key,
                0,
                egl::ATTRIB_NONE,
            ])?;
            // SAFETY: the context is current and the texture is ours.
            let framebuffer = unsafe {
                let framebuffer = self.gl.create_framebuffer()?;
                self.gl
                    .bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
                self.gl.framebuffer_texture_2d(
                    glow::FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    glow::TEXTURE_2D,
                    Some(texture),
                    0,
                );
                if self.gl.check_framebuffer_status(glow::FRAMEBUFFER) != glow::FRAMEBUFFER_COMPLETE
                {
                    return Err::<_, Box<dyn Error>>(
                        "an encoder buffer cannot be rendered to".into(),
                    );
                }
                framebuffer
            };
            Ok(framebuffer)
        };
        Ok(Nv12Target {
            luma: plane(R8, layout.width, layout.height, 0)?,
            chroma: plane(
                GR88,
                layout.width / 2,
                layout.height / 2,
                layout.chroma_offset,
            )?,
        })
    }

    fn create_buffer(
        &self,
        constraints: &Constraints,
        dmabuf: &zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
        qh: &QueueHandle<State>,
    ) -> Result<CaptureBuffer, Box<dyn Error>> {
        let (width, height) = constraints.size.ok_or("Denial sent no buffer size")?;
        let bo = if constraints.modifiers.is_empty() {
            self.gbm.create_buffer_object::<()>(
                width,
                height,
                Format::Xrgb8888,
                BufferObjectFlags::RENDERING,
            )?
        } else {
            self.gbm.create_buffer_object_with_modifiers2::<()>(
                width,
                height,
                Format::Xrgb8888,
                constraints
                    .modifiers
                    .iter()
                    .map(|&modifier| Modifier::from(modifier)),
                BufferObjectFlags::RENDERING,
            )?
        };
        let modifier: u64 = bo.modifier().into();
        let planes = bo.plane_count() as usize;
        if planes > EGL_PLANE_ATTRIBUTES.len() {
            return Err(format!("{planes}-plane buffers are unsupported").into());
        }
        let fds = (0..planes)
            .map(|plane| bo.fd_for_plane(plane as i32))
            .collect::<Result<Vec<OwnedFd>, _>>()?;

        let params = dmabuf.create_params(qh, ());
        let mut attributes = vec![
            egl::WIDTH as egl::Attrib,
            width as egl::Attrib,
            egl::HEIGHT as egl::Attrib,
            height as egl::Attrib,
            EGL_LINUX_DRM_FOURCC_EXT,
            XRGB8888 as egl::Attrib,
        ];
        for (plane, fd) in fds.iter().enumerate() {
            let offset = bo.offset(plane as i32);
            let stride = bo.stride_for_plane(plane as i32);
            params.add(
                fd.as_fd(),
                plane as u32,
                offset,
                stride,
                (modifier >> 32) as u32,
                modifier as u32,
            );
            let [fd_key, offset_key, pitch_key, low_key, high_key] = EGL_PLANE_ATTRIBUTES[plane];
            attributes.extend([
                fd_key,
                fd.as_raw_fd() as egl::Attrib,
                offset_key,
                offset as egl::Attrib,
                pitch_key,
                stride as egl::Attrib,
                low_key,
                (modifier & 0xffff_ffff) as egl::Attrib,
                high_key,
                (modifier >> 32) as egl::Attrib,
            ]);
        }
        attributes.push(egl::ATTRIB_NONE);
        let wl_buffer = params.create_immed(
            width as i32,
            height as i32,
            XRGB8888,
            zwp_linux_buffer_params_v1::Flags::empty(),
            qh,
            (),
        );
        params.destroy();

        let (image, texture) = self.import(&attributes)?;
        eprintln!("screen-record: capture buffer {width}x{height} modifier {modifier:#x}");
        Ok(CaptureBuffer {
            wl_buffer,
            image,
            texture,
            area: Area::fit((width, height), self.screen, (self.width, self.height)),
            _bo: bo,
        })
    }

    fn destroy_buffer(&self, buffer: CaptureBuffer) {
        // SAFETY: the context is current; the texture and image are ours.
        unsafe { self.gl.delete_texture(buffer.texture) };
        let _ = self.egl.destroy_image(self.display, buffer.image);
        buffer.wl_buffer.destroy();
    }

    /// Draws `buffer` scaled into its area of `framebuffer`, which has one
    /// sample for every `step` pixels, and black around it.
    fn draw(
        &self,
        buffer: &CaptureBuffer,
        framebuffer: glow::Framebuffer,
        step: u32,
        conversion: &[f32; 16],
    ) {
        let area = buffer.area;
        let [x, y, width, height] =
            [area.x, area.y, area.width, area.height].map(|pixels| pixels / step);
        // SAFETY: the context is current; all objects belong to it.
        unsafe {
            self.gl
                .bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            if (area.width, area.height) != (self.width, self.height) {
                // Images are drawn into again and again: this one may hold a
                // picture from before the screen turned. Black comes out of
                // the conversion as its constant column.
                self.gl
                    .clear_color(conversion[3], conversion[7], conversion[11], conversion[15]);
                self.gl.clear(glow::COLOR_BUFFER_BIT);
            }
            self.gl
                .viewport(x as i32, y as i32, width as i32, height as i32);
            self.gl.uniform_2_f32(
                Some(&self.tap_offset),
                0.25 / width as f32,
                0.25 / height as f32,
            );
            self.gl
                .uniform_matrix_4_f32_slice(Some(&self.conversion), true, conversion);
            self.gl.bind_texture(glow::TEXTURE_2D, Some(buffer.texture));
            self.gl.draw_arrays(glow::TRIANGLES, 0, 3);
        }
    }

    /// Scales `buffer` into `image`. An encoder buffer is complete on return.
    fn scale(&self, buffer: &CaptureBuffer, image: &mut Image) {
        match (&self.targets, image) {
            (Targets::Readback(framebuffer), Image::Pixels(pixels)) => {
                self.draw(buffer, *framebuffer, 1, &RGB);
                // SAFETY: the context is current and `pixels` holds
                // width*height RGBA.
                unsafe {
                    self.gl.read_pixels(
                        0,
                        0,
                        self.width as i32,
                        self.height as i32,
                        glow::RGBA,
                        glow::UNSIGNED_BYTE,
                        glow::PixelPackData::Slice(Some(pixels)),
                    );
                }
            }
            (Targets::Nv12(targets), Image::Slot(index)) => {
                let target = &targets[*index];
                self.draw(buffer, target.luma, 1, &LUMA);
                self.draw(buffer, target.chroma, 2, &CHROMA);
                // SAFETY: the context is current.
                unsafe { self.gl.finish() };
            }
            _ => unreachable!("an image of another target kind"),
        }
    }

    /// Fills `image` with black.
    fn black(&self, image: &mut Image) {
        match (&self.targets, image) {
            (_, Image::Pixels(pixels)) => pixels.fill(0),
            (Targets::Nv12(targets), Image::Slot(index)) => {
                let target = &targets[*index];
                // SAFETY: the context is current; the framebuffers are ours.
                unsafe {
                    for (framebuffer, value) in
                        [(target.luma, LUMA_BLACK), (target.chroma, CHROMA_ZERO)]
                    {
                        self.gl
                            .bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
                        self.gl.clear_color(value, value, 0.0, 1.0);
                        self.gl.clear(glow::COLOR_BUFFER_BIT);
                    }
                    self.gl.finish();
                }
            }
            _ => unreachable!("an image of another target kind"),
        }
    }
}

/// Writes frames at a constant rate. A captured frame fills every output tick
/// from its presentation time until the next captured frame. Each tick opens
/// a quarter period before its nominal time, so the refresh a capture aims at
/// is never on a tick boundary, whether the output refreshes at the
/// recording rate or faster.
struct ConstantRate {
    period_ns: u64,
    start_ns: Option<u64>,
    emitted: u64,
    repeated: u64,
    /// The last tick written repeats an earlier frame.
    repeating: bool,
}

impl ConstantRate {
    fn tick(&self, time_ns: u64) -> u64 {
        self.start_ns.map_or(0, |start| {
            (time_ns + self.period_ns / 4).saturating_sub(start) / self.period_ns
        })
    }

    /// Whether a frame presented at `time_ns` starts a tick not yet written.
    /// One that comes after repeats took its tick goes into the next: it may
    /// be the last change for a while.
    fn wants(&self, time_ns: u64) -> bool {
        self.start_ns.is_none() || self.repeating || self.tick(time_ns) >= self.emitted
    }

    /// Opening of the first tick not yet written. Denial fills a request on
    /// the first output refresh after it arrives, so a request made here
    /// returns a frame for exactly that tick. At the nominal tick time it
    /// would race the refresh it aims at and, on a 60 Hz output, land on
    /// every second one.
    fn next_request_ns(&self) -> u64 {
        self.start_ns.map_or(0, |start| {
            (start + self.emitted * self.period_ns).saturating_sub(self.period_ns / 4)
        })
    }

    /// Counts the repeats of the current image that fill every tick before
    /// the one containing `time_ns`.
    fn fill(&mut self, time_ns: u64) -> u64 {
        if self.start_ns.is_none() {
            return 0;
        }
        let count = self.tick(time_ns).saturating_sub(self.emitted);
        self.emitted += count;
        self.repeated += count;
        self.repeating |= count > 0;
        count
    }

    fn push(&mut self, time_ns: u64) {
        self.start_ns.get_or_insert(time_ns);
        self.emitted += 1;
        self.repeating = false;
    }
}

enum Encode {
    /// Makes this the image that later writes repeat.
    Show(Image),
    /// Writes the current image this many times.
    Write(u64),
}

/// Where the encoder thread sends frames.
enum Output {
    /// Raw frames into ffmpeg, which encodes them.
    Raw(ChildStdin),
    /// Encoder buffers into the hardware encoder, whose H.264 goes to
    /// ffmpeg.
    Hardware {
        encoder: v4l2::Encoder,
        pipe: ChildStdin,
    },
}

impl Output {
    /// Takes back `old`, which `current` replaced. An input the hardware
    /// encoder still holds is waited for: left to the next write, it could
    /// stay out of circulation while the capture waits for a free image.
    fn release(
        &mut self,
        old: Image,
        current: &Image,
        free: &SyncSender<Image>,
    ) -> std::io::Result<()> {
        match (self, old) {
            // Released by the device, `old` is freed like any non-current input.
            (Output::Hardware { encoder, pipe }, Image::Slot(index)) if encoder.holds(index) => {
                encoder.reclaim(index, pipe, &mut release_unless(current, free))?;
            }
            (_, old) => {
                let _ = free.send(old);
            }
        }
        Ok(())
    }

    fn write(
        &mut self,
        image: &Image,
        count: u64,
        free: &SyncSender<Image>,
    ) -> std::io::Result<()> {
        match (self, image) {
            (Output::Raw(pipe), Image::Pixels(pixels)) => {
                for _ in 0..count {
                    pipe.write_all(pixels)?;
                }
            }
            (Output::Hardware { encoder, pipe }, &Image::Slot(index)) => {
                for _ in 0..count {
                    encoder.encode(index, pipe, &mut release_unless(image, free))?;
                }
            }
            _ => unreachable!("an image of another output kind"),
        }
        Ok(())
    }

    /// Writes everything left, then closes ffmpeg's input.
    fn finish(self) -> std::io::Result<()> {
        match self {
            Output::Raw(_) => Ok(()),
            Output::Hardware { encoder, mut pipe } => encoder.finish(&mut pipe, &mut |_| {}),
        }
    }
}

/// Frees each input the hardware encoder releases, except the current one,
/// which later writes repeat.
fn release_unless<'a>(current: &'a Image, free: &'a SyncSender<Image>) -> impl FnMut(usize) + 'a {
    move |done| {
        if !matches!(current, &Image::Slot(index) if index == done) {
            let _ = free.send(Image::Slot(done));
        }
    }
}

/// Feeds the output from its own thread, so encoding never delays a capture
/// request. Images circulate between the two threads instead of being
/// allocated per frame.
struct Encoder {
    messages: SyncSender<Encode>,
    free: Receiver<Image>,
    thread: JoinHandle<std::io::Result<()>>,
    stopped: bool,
}

impl Encoder {
    /// Starts with `images` free to draw into and `current` shown.
    fn start(mut output: Output, images: Vec<Image>, current: Option<Image>) -> Self {
        let (messages, inbox) = sync_channel(16);
        let (recycle, free) = sync_channel(images.len() + 1);
        for image in images {
            recycle.send(image).expect("free image queue");
        }
        let thread = std::thread::spawn(move || {
            let mut current = current;
            for message in inbox {
                match message {
                    Encode::Show(next) => {
                        let old = current.replace(next);
                        if let (Some(old), Some(shown)) = (old, &current) {
                            output.release(old, shown, &recycle)?;
                        }
                    }
                    Encode::Write(count) => {
                        if let Some(image) = &current {
                            output.write(image, count, &recycle)?;
                        }
                    }
                }
            }
            output.finish()
        });
        Self {
            messages,
            free,
            thread,
            stopped: false,
        }
    }

    fn send(&mut self, message: Encode) {
        self.stopped |= self.messages.send(message).is_err();
    }

    /// A free image to draw into, or None once the encoder has stopped.
    fn image(&mut self) -> Option<Image> {
        let image = self.free.recv().ok();
        self.stopped |= image.is_none();
        image
    }

    fn show(&mut self, image: Image) {
        self.send(Encode::Show(image));
    }

    fn repeat(&mut self, count: u64) {
        if count > 0 {
            self.send(Encode::Write(count));
        }
    }

    /// Writes everything queued, then closes ffmpeg's input.
    fn finish(self) -> std::io::Result<()> {
        drop(self.messages);
        self.thread.join().expect("encoder thread panicked")
    }
}

fn wait_readable(fd: libc::c_int, timeout: Duration) -> bool {
    let mut poll = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: `poll` is one valid pollfd.
    unsafe { libc::poll(&mut poll, 1, timeout.as_millis().clamp(1, 100) as i32) > 0 }
}

/// Captures until SIGINT or SIGTERM, then waits for ffmpeg to finish.
pub fn run(options: Options) -> Result<(), Box<dyn Error>> {
    // SAFETY: the handler only stores to an atomic.
    unsafe {
        let handler = request_stop as extern "C" fn(libc::c_int) as libc::sighandler_t;
        libc::signal(libc::SIGINT, handler);
        libc::signal(libc::SIGTERM, handler);
    }

    let connection = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<State>(&connection)?;
    let qh = queue.handle();
    let output: wl_output::WlOutput = globals.bind(&qh, 1..=4, ())?;
    let dmabuf: zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1 = globals.bind(&qh, 3..=4, ())?;
    let sources: ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1 =
        globals.bind(&qh, 1..=1, ())?;
    let copier: ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1 =
        globals.bind(&qh, 1..=1, ())?;
    let source = sources.create_source(&output, &qh, ());
    let open_session = || {
        copier.create_session(
            &source,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &qh,
            (),
        )
    };

    // Denial offers capture only while the output is powered, and stops
    // every session when it powers off.
    let mut state = State::default();
    let mut session = Some(open_session());
    let mut announced = false;
    let constraints = loop {
        queue.blocking_dispatch(&mut state)?;
        if let Some(constraints) = state.constraints.take() {
            break constraints;
        }
        if state.stopped {
            if !std::mem::replace(&mut announced, true) {
                eprintln!("screen-record: waiting for the output to power on");
            }
            state.stopped = false;
            session.take().expect("capture session").destroy();
            std::thread::sleep(RETRY);
            if STOP.load(Ordering::Relaxed) {
                return Ok(());
            }
            session = Some(open_session());
        }
    };
    state.constraints_changed = false;
    let (source_width, source_height) = constraints.size.ok_or("Denial sent no buffer size")?;
    let shorter = source_width.min(source_height) as u64;
    let scaled = |side: u32| ((side as u64 * options.size as u64 / shorter) as u32 + 1) & !1;
    let (width, height) = (scaled(source_width), scaled(source_height));
    let fps = options.fps.to_string();
    // A hardware encoder that does not open leaves the encoding to ffmpeg.
    let hardware = options.hardware.as_ref().and_then(|hardware| {
        v4l2::Encoder::open(
            &hardware.device,
            width,
            height,
            options.fps,
            hardware.bitrate,
        )
        .inspect_err(|error| {
            eprintln!(
                "screen-record: {} does not encode: {error}",
                hardware.device.display()
            )
        })
        .ok()
    });
    // The encoder may have fitted the picture into its own limits; draw at
    // the size it encodes.
    let (width, height) = match &hardware {
        Some((_, _, layout)) => (layout.width, layout.height),
        None => (width, height),
    };
    let mut ffmpeg = Command::new("ffmpeg");
    ffmpeg.args(["-hide_banner", "-loglevel", "warning", "-nostdin"]);
    if hardware.is_some() {
        // Each frame takes the next tick, and the stream's own timing says
        // so: H.264 ticks at twice the frame rate, which Iris writes as the
        // frame rate itself.
        let tick = format!("1/({fps}*TB)");
        ffmpeg
            .args(["-f", "h264", "-i", "pipe:0", "-c:v", "copy", "-bsf:v"])
            .arg(format!(
                "h264_metadata=tick_rate={},setts=ts=N*{tick}:duration={tick}",
                options.fps * 2
            ))
            .args(["-video_track_timescale", &fps]);
    } else {
        ffmpeg
            .args(["-f", "rawvideo", "-pixel_format", "rgb0"])
            .args(["-video_size", &format!("{width}x{height}")])
            .args(["-framerate", &fps, "-i", "pipe:0"])
            .args(&options.codec);
    }
    eprintln!(
        "screen-record: {source_width}x{source_height} -> {width}x{height} at {fps} fps, {}",
        match (&hardware, &options.hardware) {
            (Some(_), Some(device)) => format!("H.264 on {}", device.device.display()),
            _ => "encoded by ffmpeg".to_owned(),
        }
    );

    let gpu = Gpu::new(
        RENDER_NODE,
        (source_width, source_height),
        width,
        height,
        hardware
            .as_ref()
            .map(|(_, buffers, layout)| (buffers.as_slice(), *layout)),
    )?;
    let mut buffers = [
        Some(gpu.create_buffer(&constraints, &dmabuf, &qh)?),
        Some(gpu.create_buffer(&constraints, &dmabuf, &qh)?),
    ];
    let mut constraints = constraints;

    let mut ffmpeg = ffmpeg
        .args(&options.ffmpeg)
        .stdin(Stdio::piped())
        // Terminal Ctrl+C reaches only this process; ffmpeg ends at EOF.
        .process_group(0)
        .spawn()?;
    let pipe = ffmpeg.stdin.take().ok_or("ffmpeg has no stdin")?;
    let mut encoder = match hardware {
        Some((encoder, buffers, _)) => Encoder::start(
            Output::Hardware { encoder, pipe },
            (0..buffers.len()).map(Image::Slot).collect(),
            None,
        ),
        None => {
            let image = || Image::Pixels(vec![0u8; width as usize * height as usize * 4]);
            Encoder::start(
                Output::Raw(pipe),
                (1..4).map(|_| image()).collect(),
                Some(image()),
            )
        }
    };
    let mut rate = ConstantRate {
        period_ns: 1_000_000_000 / options.fps as u64,
        start_ns: None,
        emitted: 0,
        repeated: 0,
        repeating: false,
    };
    let mut in_flight: Option<(frame_v1::ExtImageCopyCaptureFrameV1, usize)> = None;
    // A captured buffer, scaled once the next capture has been requested.
    let mut captured_buffer: Option<usize> = None;
    let mut next_buffer = 0;
    let mut captured = 0u64;
    let mut skipped = 0u64;
    let mut failed = 0u64;
    // Time from a refresh to its Ready event, and requests sent after the
    // refresh they aimed at. Either one caps the capture rate.
    let (mut ready_lag_ns, mut ready_lag_max_ns) = (0u64, 0u64);
    let mut late = 0u64;
    let mut retry_ns = 0;
    let mut dark = false;

    while !STOP.load(Ordering::Relaxed) && !encoder.stopped {
        // One capture per output tick: a 120 Hz output is neither copied by
        // Denial nor scaled here twice per written frame. New buffers wait
        // until the captured one has been scaled.
        let next_request_ns = rate.next_request_ns();
        if let Some(live_session) = session.as_ref()
            && !state.stopped
            && in_flight.is_none()
            && monotonic_ns() >= next_request_ns
            && !(state.constraints_changed && captured_buffer.is_some())
        {
            if rate.start_ns.is_some() && monotonic_ns() > next_request_ns + rate.period_ns / 4 {
                late += 1;
            }
            if state.constraints_changed {
                state.constraints_changed = false;
                constraints = state.constraints.take().unwrap_or(constraints);
                for slot in &mut buffers {
                    if let Some(buffer) = slot.take() {
                        gpu.destroy_buffer(buffer);
                    }
                    *slot = Some(gpu.create_buffer(&constraints, &dmabuf, &qh)?);
                }
            }
            let buffer = buffers[next_buffer].as_ref().expect("capture buffer");
            let (buffer_width, buffer_height) = constraints.size.expect("buffer size");
            let frame = live_session.create_frame(&qh, ());
            frame.attach_buffer(&buffer.wl_buffer);
            frame.damage_buffer(0, 0, buffer_width as i32, buffer_height as i32);
            frame.capture();
            in_flight = Some((frame, next_buffer));
            next_buffer ^= 1;
        }

        if let Some(index) = captured_buffer.take() {
            let Some(mut image) = encoder.image() else {
                break;
            };
            gpu.scale(buffers[index].as_ref().expect("capture buffer"), &mut image);
            encoder.show(image);
            encoder.repeat(1);
        }

        if state.stopped {
            // The output powered off. The recording shows black until a new
            // session gets frames again.
            state.stopped = false;
            if let Some((frame, _)) = in_flight.take() {
                frame.destroy();
            }
            state.frame = None;
            session.take().expect("capture session").destroy();
            encoder.repeat(rate.fill(monotonic_ns()));
            let Some(mut black) = encoder.image() else {
                break;
            };
            gpu.black(&mut black);
            encoder.show(black);
            retry_ns = monotonic_ns() + RETRY.as_nanos() as u64;
            if !std::mem::replace(&mut dark, true) {
                eprintln!("screen-record: output off, recording black");
            }
        }
        if session.is_none() {
            if monotonic_ns() >= retry_ns {
                session = Some(open_session());
            } else {
                encoder.repeat(rate.fill(monotonic_ns()));
                std::thread::sleep(RETRY);
                continue;
            }
        }

        connection.flush()?;
        if let Some(guard) = queue.prepare_read() {
            let wait = if in_flight.is_some() {
                Duration::from_nanos(2 * rate.period_ns)
            } else {
                Duration::from_nanos(next_request_ns.saturating_sub(monotonic_ns()))
            };
            if wait_readable(guard.connection_fd().as_raw_fd(), wait) {
                match guard.read() {
                    Err(WaylandError::Io(io)) if io.kind() == std::io::ErrorKind::WouldBlock => {}
                    result => {
                        result?;
                    }
                }
            }
        }
        queue.dispatch_pending(&mut state)?;

        let Some(result) = state.frame.take() else {
            // Nothing moves: the repeats are written as time passes. Left to
            // the next frame, all of them would reach the encoder at once, and
            // captures would wait for a free image until it is through.
            let settled = monotonic_ns().saturating_sub(REPEAT_DELAY.as_nanos() as u64);
            encoder.repeat(rate.fill(settled));
            continue;
        };
        let (frame, index) = in_flight.take().expect("frame result without a frame");
        frame.destroy();
        match result {
            FrameResult::Ready(presented) => {
                captured += 1;
                if std::mem::take(&mut dark) {
                    eprintln!("screen-record: output on, recording again");
                }
                let time = presented.unwrap_or_else(monotonic_ns);
                let ready_lag = monotonic_ns().saturating_sub(time);
                ready_lag_ns += ready_lag;
                ready_lag_max_ns = ready_lag_max_ns.max(ready_lag);
                if !rate.wants(time) {
                    skipped += 1;
                    continue;
                }
                encoder.repeat(rate.fill(time));
                rate.push(time);
                captured_buffer = Some(index);
            }
            FrameResult::Failed(WEnum::Value(frame_v1::FailureReason::Stopped)) => {
                state.stopped = true;
            }
            FrameResult::Failed(reason) => {
                failed += 1;
                if failed % 60 == 1 {
                    eprintln!("screen-record: frame failed: {reason:?}");
                }
            }
        }
    }

    // Hold the last image until the stop request so a still ending keeps
    // its length.
    if let Some(index) = captured_buffer.take()
        && let Some(mut image) = encoder.image()
    {
        gpu.scale(buffers[index].as_ref().expect("capture buffer"), &mut image);
        encoder.show(image);
        encoder.repeat(1);
    }
    encoder.repeat(rate.fill(monotonic_ns()));
    let written = encoder.finish();
    let status = ffmpeg.wait()?;
    eprintln!(
        "screen-record: {captured} captured ({skipped} early), {} written ({} repeated), {failed} failed",
        rate.emitted, rate.repeated
    );
    eprintln!(
        "screen-record: ready {:.1} ms after refresh (max {:.1}), {late} late requests",
        ready_lag_ns as f64 / captured.max(1) as f64 / 1e6,
        ready_lag_max_ns as f64 / 1e6
    );
    written?;
    if !status.success() {
        return Err(format!("ffmpeg exited with {status}").into());
    }
    Ok(())
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<session_v1::ExtImageCopyCaptureSessionV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &session_v1::ExtImageCopyCaptureSessionV1,
        event: session_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            session_v1::Event::BufferSize { width, height } => {
                state.pending.size = Some((width, height));
            }
            session_v1::Event::DmabufFormat { format, modifiers } if format == XRGB8888 => {
                state.pending.modifiers = modifiers
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .map(|bytes| u64::from_ne_bytes(*bytes))
                    .collect();
            }
            session_v1::Event::Done => {
                state.constraints = Some(std::mem::take(&mut state.pending));
                state.constraints_changed = true;
            }
            session_v1::Event::Stopped => state.stopped = true,
            _ => {}
        }
    }
}

impl Dispatch<frame_v1::ExtImageCopyCaptureFrameV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &frame_v1::ExtImageCopyCaptureFrameV1,
        event: frame_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            frame_v1::Event::PresentationTime {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
            } => {
                let seconds = (u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo);
                state.presented = Some(seconds * 1_000_000_000 + u64::from(tv_nsec));
            }
            frame_v1::Event::Ready => {
                state.frame = Some(FrameResult::Ready(state.presented.take()));
            }
            frame_v1::Event::Failed { reason } => {
                state.presented = None;
                state.frame = Some(FrameResult::Failed(reason));
            }
            _ => {}
        }
    }
}

macro_rules! ignore_events {
    ($($interface:ty),* $(,)?) => {$(
        impl Dispatch<$interface, ()> for State {
            fn event(
                _: &mut Self,
                _: &$interface,
                _: <$interface as wayland_client::Proxy>::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
    )*};
}

ignore_events!(
    wl_output::WlOutput,
    wl_buffer::WlBuffer,
    zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
    zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1,
    ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
    ext_image_capture_source_v1::ExtImageCaptureSourceV1,
    ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1,
);

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    const PORTRAIT: (u32, u32) = (1080, 2340);
    const LANDSCAPE: (u32, u32) = (2340, 1080);

    fn area(x: u32, y: u32, width: u32, height: u32) -> Area {
        Area {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn the_screen_a_recording_started_with_fills_it() {
        for (screen, frame) in [
            (PORTRAIT, PORTRAIT),
            // Scaled to 1080 and rounded to even.
            ((1084, 2412), (1080, 2404)),
            // Scaled again, to an encoder's largest height.
            ((1080, 2340), (996, 2160)),
            // An encoder without a crop encodes its whole aligned buffer.
            ((1080, 2340), (1088, 2352)),
        ] {
            let whole = area(0, 0, frame.0, frame.1);
            assert_eq!(Area::fit(screen, screen, frame), whole);
        }
        // Another resolution of the same screen, in either direction.
        let (sharp, coarse) = ((1440, 3168), (1080, 2376));
        assert_eq!(Area::fit(coarse, sharp, coarse), area(0, 0, 1080, 2376));
        assert_eq!(Area::fit(sharp, coarse, coarse), area(0, 0, 1080, 2376));
        assert_eq!(
            Area::fit((1080, 2376), (1264, 2780), (1080, 2376)),
            area(0, 0, 1080, 2376)
        );
    }

    #[test]
    fn a_turned_screen_keeps_its_proportions() {
        assert_eq!(
            Area::fit(LANDSCAPE, PORTRAIT, PORTRAIT),
            area(0, 920, 1080, 498)
        );
        assert_eq!(
            Area::fit(PORTRAIT, LANDSCAPE, LANDSCAPE),
            area(920, 0, 498, 1080)
        );
        assert_eq!(
            Area::fit((2412, 1084), (1084, 2412), (1080, 2404)),
            area(0, 958, 1080, 486)
        );
        // A wider mode of the same height.
        assert_eq!(
            Area::fit((2560, 1080), (1920, 1080), (1920, 1080)),
            area(0, 134, 1920, 810)
        );
    }

    ignore_events!(wl_registry::WlRegistry);

    /// Encoder buffers a GPU draws into, made by GBM in place of an encoder.
    fn encoder_buffers(node: &str) -> Result<(Vec<OwnedFd>, v4l2::Layout), Box<dyn Error>> {
        let gbm = gbm::Device::new(File::options().read(true).write(true).open(node)?)?;
        let (width, height) = PORTRAIT;
        let bo = gbm.create_buffer_object::<()>(
            width,
            height * 3 / 2,
            Format::R8,
            BufferObjectFlags::RENDERING | BufferObjectFlags::LINEAR,
        )?;
        let layout = v4l2::Layout {
            width,
            height,
            stride: bo.stride(),
            chroma_offset: bo.stride() * height,
        };
        Ok((vec![bo.fd()?], layout))
    }

    /// Paints the quarters of `buffer`, by rows from its first pixel.
    fn paint(gpu: &Gpu, buffer: &CaptureBuffer, (width, height): (u32, u32), rgb: [[f32; 3]; 4]) {
        let (width, height) = (width as i32 / 2, height as i32 / 2);
        let gl = &gpu.gl;
        // SAFETY: the context is current; the objects belong to it.
        unsafe {
            let framebuffer = gl.create_framebuffer().unwrap();
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(buffer.texture),
                0,
            );
            gl.enable(glow::SCISSOR_TEST);
            for (index, [red, green, blue]) in (0..).zip(rgb) {
                gl.scissor(index % 2 * width, index / 2 * height, width, height);
                gl.clear_color(red, green, blue, 1.0);
                gl.clear(glow::COLOR_BUFFER_BIT);
            }
            gl.disable(glow::SCISSOR_TEST);
            gl.delete_framebuffer(framebuffer);
        }
    }

    /// Checks every sample of a plane that shows `rgb` quarters in `area`.
    fn check(
        gpu: &Gpu,
        framebuffer: glow::Framebuffer,
        step: u32,
        conversion: &[f32; 16],
        area: Area,
        rgb: [[f32; 3]; 4],
    ) {
        let (columns, rows) = (gpu.width / step, gpu.height / step);
        let mut pixels = vec![0u8; (columns * rows * 4) as usize];
        // SAFETY: the context is current and `pixels` holds columns*rows RGBA.
        unsafe {
            gpu.gl
                .bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            gpu.gl.read_pixels(
                0,
                0,
                columns as i32,
                rows as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut pixels)),
            );
        }
        // Red and green: all that NV12's planes have.
        let expected = |[red, green, blue]: [f32; 3]| {
            [&conversion[..4], &conversion[4..8]].map(|row| {
                let value = row[0] * red + row[1] * green + row[2] * blue + row[3];
                (value * 255.0).round() as i32
            })
        };
        for (index, pixel) in (0..).zip(pixels.as_chunks::<4>().0) {
            let (x, y) = (index % columns * step, index / columns * step);
            let inside = (area.x..area.x + area.width).contains(&x)
                && (area.y..area.y + area.height).contains(&y);
            let colour = if inside {
                let (right, down) = (
                    (x - area.x) * 2 / area.width,
                    (y - area.y) * 2 / area.height,
                );
                // Colours mix where the quarters meet.
                if (x - area.x).abs_diff(area.width / 2) <= 2 * step
                    || (y - area.y).abs_diff(area.height / 2) <= 2 * step
                {
                    continue;
                }
                rgb[(down * 2 + right) as usize]
            } else {
                [0.0; 3]
            };
            for (found, expected) in pixel.iter().zip(expected(colour)) {
                assert!(
                    i32::from(*found).abs_diff(expected) <= 1,
                    "{found} for {expected} at {x},{y} with one sample in {step} pixels"
                );
            }
        }
    }

    /// Draws a portrait screen, then a landscape one, then the portrait one
    /// again into the same image, as a recording does.
    #[test]
    #[ignore = "draws off screen on a GPU that renders into linear buffers"]
    fn a_turn_leaves_nothing_of_the_old_picture() {
        let (client, _server) = UnixStream::pair().unwrap();
        let connection = Connection::from_socket(client).unwrap();
        let qh = connection.new_event_queue::<State>().handle();
        let registry = connection.display().get_registry(&qh, ());
        let dmabuf = registry.bind::<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1, _, _>(1, 3, &qh, ());

        const WHITE: [[f32; 3]; 4] = [[1.0; 3]; 4];
        const QUARTERS: [[f32; 3]; 4] = [
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
            [1.0, 1.0, 1.0],
        ];
        let turns = |gpu: &Gpu| {
            for (size, area, rgb) in [
                (PORTRAIT, area(0, 0, 1080, 2340), WHITE),
                (LANDSCAPE, area(0, 920, 1080, 498), QUARTERS),
                (PORTRAIT, area(0, 0, 1080, 2340), QUARTERS),
            ] {
                let constraints = Constraints {
                    size: Some(size),
                    modifiers: vec![Modifier::Linear.into()],
                };
                let buffer = gpu.create_buffer(&constraints, &dmabuf, &qh).unwrap();
                paint(gpu, &buffer, size, rgb);
                match &gpu.targets {
                    Targets::Readback(framebuffer) => {
                        let pixels = vec![0; (gpu.width * gpu.height * 4) as usize];
                        gpu.scale(&buffer, &mut Image::Pixels(pixels));
                        check(gpu, *framebuffer, 1, &RGB, area, rgb);
                    }
                    Targets::Nv12(targets) => {
                        gpu.scale(&buffer, &mut Image::Slot(0));
                        check(gpu, targets[0].luma, 1, &LUMA, area, rgb);
                        check(gpu, targets[0].chroma, 2, &CHROMA, area, rgb);
                    }
                }
                gpu.destroy_buffer(buffer);
            }
        };
        let (width, height) = PORTRAIT;
        let (nv12, node) = (128..136)
            .map(|minor| format!("/dev/dri/renderD{minor}"))
            .find_map(|node| {
                let (fds, layout) = encoder_buffers(&node).ok()?;
                let gpu = Gpu::new(&node, PORTRAIT, width, height, Some((&fds, layout))).ok()?;
                Some((gpu, node))
            })
            .expect("a GPU that renders into linear buffers");
        turns(&nv12);
        // Makes its own context current; the first one's GBM device must
        // live until then.
        let readback = Gpu::new(&node, PORTRAIT, width, height, None).unwrap();
        turns(&readback);
    }
}
