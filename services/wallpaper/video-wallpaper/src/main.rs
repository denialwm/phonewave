//! Plays a video, looped, as a background layer surface. The hardware
//! decoder writes each frame into a buffer the compositor samples as it is,
//! and a frame goes out only when the compositor asks for one: Denial asks
//! only while it shows the wallpaper, so a covered or dark wallpaper decodes
//! nothing.

mod config;
mod decoder;
mod mp4;
mod nv12;
mod refusal;
mod still;
mod transform;
mod v4l2;
#[cfg(target_arch = "x86_64")]
mod vaapi;

use std::collections::{HashMap, HashSet, VecDeque};
use std::error::Error;
use std::ffi::OsStr;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer::{self, WlBuffer},
    wl_callback::{self, WlCallback},
    wl_compositor::WlCompositor,
    wl_output::{self, Transform as WlTransform, WlOutput},
    wl_region::WlRegion,
    wl_registry::{self, WlRegistry},
    wl_surface::WlSurface,
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::color_representation::v1::client::{
    wp_color_representation_manager_v1::{self, WpColorRepresentationManagerV1},
    wp_color_representation_surface_v1::{Coefficients, Range, WpColorRepresentationSurfaceV1},
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1::{self, ZwpLinuxBufferParamsV1},
    zwp_linux_dmabuf_feedback_v1::{self, ZwpLinuxDmabufFeedbackV1},
    zwp_linux_dmabuf_v1::{self, ZwpLinuxDmabufV1},
};
use wayland_protocols::wp::viewporter::client::{
    wp_viewport::WpViewport, wp_viewporter::WpViewporter,
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{Layer, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self, Anchor, ZwlrLayerSurfaceV1},
};

use config::Config;
use decoder::Decoder;
use mp4::{Color, Matrix};
use refusal::Refusal;
use transform::Transform;

const DRM_FORMAT_NV12: u32 = u32::from_le_bytes(*b"NV12");
const DRM_FORMAT_MOD_LINEAR: u64 = 0;
const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

/// A wait for the compositor this long means it stopped showing us.
const UNSEEN_AFTER: Duration = Duration::from_secs(1);

/// The exit code for a video that will not play however often it is tried.
/// The unit does not start again after it.
const UNPLAYABLE: i32 = 65;

struct App {
    /// NV12 modifiers the compositor takes.
    nv12_modifiers: Vec<u64>,
    /// The YCbCr matrices and ranges the compositor can be told of.
    matrices: Vec<(Coefficients, Range)>,
    /// The graphics card the compositor draws with, when it says.
    device: Option<libc::dev_t>,
    /// The formats dma-buf feedback refers to by index: format, modifier.
    format_table: Vec<(u32, u64)>,
    /// Every output with its name, by registry name.
    outputs: HashMap<u32, (WlOutput, Option<String>)>,
    /// The surface size the compositor configured.
    size: Option<(u32, u32)>,
    configured: bool,
    /// The compositor asked for the next frame.
    frame_wanted: bool,
    /// Buffers the compositor gave back, by frame index.
    released: Vec<u32>,
    closed: bool,
}

impl App {
    fn new() -> Self {
        Self {
            nv12_modifiers: Vec::new(),
            matrices: Vec::new(),
            device: None,
            format_table: Vec::new(),
            outputs: HashMap::new(),
            size: None,
            configured: false,
            frame_wanted: true,
            released: Vec::new(),
            closed: false,
        }
    }

    fn add_output(
        &mut self,
        registry: &WlRegistry,
        name: u32,
        version: u32,
        qh: &QueueHandle<Self>,
    ) {
        let output = registry.bind(name, version.min(4), qh, name);
        self.outputs.insert(name, (output, None));
    }

    /// The output called `wanted`, once the compositor has it.
    fn output(&self, wanted: &str) -> Option<&WlOutput> {
        self.outputs
            .values()
            .find(|(_, name)| name.as_deref() == Some(wanted))
            .map(|(output, _)| output)
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for App {
    fn event(
        app: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } if interface == WlOutput::interface().name => {
                app.add_output(registry, name, version, qh);
            }
            wl_registry::Event::GlobalRemove { name } => {
                if let Some((output, _)) = app.outputs.remove(&name)
                    && output.version() >= 3
                {
                    output.release();
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlOutput, u32> for App {
    fn event(
        app: &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        global: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event
            && let Some((_, known)) = app.outputs.get_mut(global)
        {
            *known = Some(name);
        }
    }
}

impl Dispatch<ZwpLinuxDmabufFeedbackV1, ()> for App {
    fn event(
        app: &mut Self,
        _: &ZwpLinuxDmabufFeedbackV1,
        event: zwp_linux_dmabuf_feedback_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwp_linux_dmabuf_feedback_v1::Event;
        match event {
            Event::FormatTable { fd, size } => {
                app.format_table = read_format_table(&fd, size as usize);
            }
            Event::MainDevice { device } => {
                app.device = device.try_into().ok().map(libc::dev_t::from_ne_bytes);
            }
            Event::TrancheFormats { indices } => {
                for index in indices.as_chunks::<2>().0 {
                    let index = u16::from_ne_bytes(*index);
                    if let Some(&(DRM_FORMAT_NV12, modifier)) =
                        app.format_table.get(usize::from(index))
                    {
                        app.nv12_modifiers.push(modifier);
                    }
                }
            }
            _ => {}
        }
    }
}

/// The compositor's format table: 16 bytes an entry, a format, padding and a
/// modifier. Empty when it cannot be read.
fn read_format_table(fd: &OwnedFd, size: usize) -> Vec<(u32, u64)> {
    // SAFETY: maps the file the compositor sent, privately as the protocol
    // asks, and unmaps it once copied.
    unsafe {
        let table = libc::mmap(
            std::ptr::null_mut(),
            size,
            libc::PROT_READ,
            libc::MAP_PRIVATE,
            fd.as_raw_fd(),
            0,
        );
        if table == libc::MAP_FAILED {
            return Vec::new();
        }
        let entries = std::slice::from_raw_parts(table.cast::<u8>(), size)
            .as_chunks::<16>()
            .0
            .iter()
            .map(|entry| {
                (
                    u32::from_ne_bytes(entry[..4].try_into().unwrap()),
                    u64::from_ne_bytes(entry[8..].try_into().unwrap()),
                )
            })
            .collect();
        libc::munmap(table, size);
        entries
    }
}

/// The formats of a compositor without feedback.
impl Dispatch<ZwpLinuxDmabufV1, ()> for App {
    fn event(
        app: &mut Self,
        _: &ZwpLinuxDmabufV1,
        event: zwp_linux_dmabuf_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_linux_dmabuf_v1::Event::Modifier {
            format,
            modifier_hi,
            modifier_lo,
        } = event
            && format == DRM_FORMAT_NV12
        {
            app.nv12_modifiers
                .push(u64::from(modifier_hi) << 32 | u64::from(modifier_lo));
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for App {
    fn event(
        app: &mut Self,
        layer: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } => {
                layer.ack_configure(serial);
                app.size = Some((width, height));
                app.configured = false;
            }
            zwlr_layer_surface_v1::Event::Closed => app.closed = true,
            _ => {}
        }
    }
}

impl Dispatch<WlCallback, ()> for App {
    fn event(
        app: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            app.frame_wanted = true;
        }
    }
}

impl Dispatch<WlBuffer, u32> for App {
    fn event(
        app: &mut Self,
        _: &WlBuffer,
        event: wl_buffer::Event,
        index: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            app.released.push(*index);
        }
    }
}

impl Dispatch<ZwpLinuxBufferParamsV1, ()> for App {
    fn event(
        _: &mut Self,
        _: &ZwpLinuxBufferParamsV1,
        event: zwp_linux_buffer_params_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_linux_buffer_params_v1::Event::Failed = event {
            eprintln!("video-wallpaper: the compositor refused a frame buffer");
        }
    }
}

impl Dispatch<WpColorRepresentationManagerV1, ()> for App {
    fn event(
        app: &mut Self,
        _: &WpColorRepresentationManagerV1,
        event: wp_color_representation_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_color_representation_manager_v1::Event::SupportedCoefficientsAndRanges {
            coefficients: WEnum::Value(coefficients),
            range: WEnum::Value(range),
        } = event
        {
            app.matrices.push((coefficients, range));
        }
    }
}

delegate_noop!(App: ignore WlCompositor);
delegate_noop!(App: ignore WlSurface);
delegate_noop!(App: ignore WlRegion);
delegate_noop!(App: ZwlrLayerShellV1);
delegate_noop!(App: WpViewporter);
delegate_noop!(App: WpViewport);
delegate_noop!(App: WpColorRepresentationSurfaceV1);

/// What a decoder is opened for.
#[derive(Clone, Copy)]
enum Need {
    /// Frames on screen, on their way there, and decoded ahead.
    Playback,
    /// The first frame, and no memory for more than it takes.
    OneFrame,
}

/// The V4L2 decoder phones have, else the graphics card's VA-API.
fn open_decoder(
    track: &mp4::Track,
    device: Option<libc::dev_t>,
    need: Need,
) -> io::Result<Box<dyn Decoder>> {
    let spare_frames = match need {
        Need::Playback => 4,
        Need::OneFrame => 1,
    };
    if let Some(decoder) = v4l2::V4l2Decoder::open(track, spare_frames)? {
        return Ok(Box::new(decoder));
    }
    #[cfg(target_arch = "x86_64")]
    {
        let frames_out = match need {
            Need::Playback => 6,
            Need::OneFrame => 1,
        };
        if let Some(decoder) = vaapi::VaapiDecoder::open(track, device, frames_out)? {
            return Ok(Box::new(decoder));
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = device;
    Err(Refusal::NoDecoder(track.codec.name()).into())
}

/// The graphics card the session's compositor draws with; None without a
/// compositor.
#[cfg(target_arch = "x86_64")]
fn compositor_device() -> Option<libc::dev_t> {
    let connection = Connection::connect_to_env().ok()?;
    let (globals, mut queue) = registry_queue_init::<App>(&connection).ok()?;
    let qh = queue.handle();
    let dmabuf: ZwpLinuxDmabufV1 = globals.bind(&qh, 4..=4, ()).ok()?;
    let _feedback = dmabuf.get_default_feedback(&qh, ());
    let mut app = App::new();
    queue.roundtrip(&mut app).ok()?;
    app.device
}

/// The wallpaper's surface on one screen.
struct Wallpaper {
    surface: WlSurface,
    viewport: WpViewport,
    /// Names the video's colors where they are not what is assumed.
    representation: Option<WpColorRepresentationSurfaceV1>,
    layer: ZwlrLayerSurfaceV1,
}

impl Drop for Wallpaper {
    fn drop(&mut self) {
        if let Some(representation) = &self.representation {
            representation.destroy();
        }
        self.viewport.destroy();
        self.layer.destroy();
        self.surface.destroy();
    }
}

/// How the video's frames are shown.
#[derive(Clone, Copy)]
struct Layout {
    /// The picture's rectangle in an upright buffer.
    visible: [u32; 4],
    /// What the compositor is told of the colors.
    named: Option<(Coefficients, Range)>,
}

/// What to tell the compositor of a video's colors: nothing where it
/// assumes the same of a `buffer`-sized frame.
fn representation(color: Color, buffer: (u32, u32)) -> Option<(Coefficients, Range)> {
    let named = color.resolve(buffer);
    (named != Color::assumed(buffer)).then_some((
        match named.0 {
            Matrix::Bt601 => Coefficients::Bt601,
            Matrix::Bt709 => Coefficients::Bt709,
            Matrix::Bt2020 => Coefficients::Bt2020,
        },
        if named.1 { Range::Full } else { Range::Limited },
    ))
}

/// The protocol's name for a turn: the client's turn is undone by turning
/// clockwise, then mirroring.
fn buffer_transform(transform: Transform) -> WlTransform {
    match (transform.mirrored, transform.turns) {
        (false, 0) => WlTransform::Normal,
        (false, 1) => WlTransform::_90,
        (false, 2) => WlTransform::_180,
        (false, _) => WlTransform::_270,
        (true, 0) => WlTransform::Flipped,
        (true, 1) => WlTransform::Flipped90,
        (true, 2) => WlTransform::Flipped180,
        (true, _) => WlTransform::Flipped270,
    }
}

/// The part of a `buffer`-sized frame that covers a `surface`-sized area
/// without stretching: x, y, width, height in buffer pixels.
fn cover(visible: [u32; 4], surface: (u32, u32)) -> [f64; 4] {
    let [x, y, w, h] = visible.map(f64::from);
    let (sw, sh) = (f64::from(surface.0.max(1)), f64::from(surface.1.max(1)));
    let scale = (sw / w).max(sh / h);
    let (cw, ch) = (sw / scale, sh / scale);
    [x + (w - cw) / 2.0, y + (h - ch) / 2.0, cw, ch]
}

struct Timer(OwnedFd);

impl Timer {
    fn new() -> std::io::Result<Self> {
        // SAFETY: plain syscall.
        let fd = unsafe {
            libc::timerfd_create(
                libc::CLOCK_MONOTONIC,
                libc::TFD_NONBLOCK | libc::TFD_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: just created.
        Ok(Self(unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    /// Fires once after `delay`; None disarms it.
    fn set(&self, delay: Option<Duration>) {
        let mut spec: libc::itimerspec = unsafe { std::mem::zeroed() };
        if let Some(delay) = delay {
            let delay = delay.max(Duration::from_micros(1));
            spec.it_value.tv_sec = delay.as_secs() as _;
            spec.it_value.tv_nsec = delay.subsec_nanos() as _;
        }
        // SAFETY: a valid timer and spec.
        unsafe { libc::timerfd_settime(self.0.as_raw_fd(), 0, &spec, std::ptr::null_mut()) };
    }

    fn drain(&self) {
        let mut expirations = 0u64;
        // SAFETY: reads eight bytes into a u64.
        unsafe { libc::read(self.0.as_raw_fd(), (&raw mut expirations).cast(), 8) };
    }
}

const USAGE: &str = "usage: video-wallpaper [FILE [OUTPUT]]
       video-wallpaper stop
       video-wallpaper check FILE
       video-wallpaper still FILE OUT.png [LONGEST]";

fn main() {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    let arguments: Vec<&OsStr> = arguments.iter().map(|argument| &**argument).collect();
    let code = match arguments[..] {
        [command, file] if command == "check" => answer(|| {
            let track = mp4::Track::open(Path::new(file))?;
            still::check(&track)?;
            Ok(track)
        }),
        [command, file, out, ref rest @ ..] if command == "still" && rest.len() <= 1 => {
            let longest = rest
                .first()
                .map(|longest| longest.to_str().and_then(|text| text.parse().ok()));
            if longest == Some(None) || longest == Some(Some(0)) {
                usage()
            } else {
                answer(|| {
                    let track = mp4::Track::open(Path::new(file))?;
                    still::still(&track, Path::new(out), longest.flatten())?;
                    Ok(track)
                })
            }
        }
        [command] if command == "stop" => stop(),
        [command, ..] if command == "check" || command == "still" || command == "stop" => usage(),
        [option, ..] if option.to_string_lossy().starts_with('-') => usage(),
        [] => match Config::read() {
            Ok(Some(config)) => play(&config),
            // The person went back to a still wallpaper.
            Ok(None) => 0,
            Err(error) => {
                eprintln!("video-wallpaper: {error}");
                UNPLAYABLE
            }
        },
        [video] | [video, _] => play(&Config {
            video: PathBuf::from(video),
            output: arguments
                .get(1)
                .map(|output| output.to_string_lossy().into()),
        }),
        _ => usage(),
    };
    std::process::exit(code);
}

/// Goes back to the still wallpaper for good: the video is forgotten first,
/// then the unit stops.
fn stop() -> i32 {
    let stopped = config::forget().and_then(|()| {
        std::process::Command::new("systemctl")
            .args(["--user", "stop", "video-wallpaper.service"])
            .status()
    });
    match stopped {
        Ok(status) if status.success() => 0,
        Ok(_) => 1,
        Err(error) => {
            eprintln!("video-wallpaper: {error}");
            1
        }
    }
}

fn usage() -> i32 {
    eprintln!("{USAGE}");
    2
}

/// Runs a command that answers another program: a line of JSON about the
/// video, or one sentence about what is wrong with it and nothing else.
fn answer(command: impl FnOnce() -> Result<mp4::Track, Refusal>) -> i32 {
    #[cfg(target_arch = "x86_64")]
    vaapi::quiet();
    let watchdog = still::Watchdog::start();
    let answered = command();
    drop(watchdog);
    match answered {
        Ok(track) => {
            println!("{}", still::describe(&track));
            0
        }
        Err(refusal) => {
            eprintln!("{}", refusal.sentence(refusal::chinese()));
            1
        }
    }
}

/// Plays until stopped. Returns the exit code when it ends by itself.
fn play(config: &Config) -> i32 {
    let track = match mp4::Track::open(&config.video) {
        Ok(track) => track,
        Err(refusal) => {
            eprintln!("video-wallpaper: {}: {refusal}", config.video.display());
            // A video that was deleted is no failure: the still wallpaper
            // stays until another is chosen.
            return if refusal == Refusal::Missing {
                0
            } else {
                UNPLAYABLE
            };
        }
    };
    let Err(error) = run(config, &track) else {
        return 0;
    };
    eprintln!("video-wallpaper: {error}");
    // The file or the decoder's limits will be the same the next time; a
    // decoder that is missing may only be late.
    let lasting = error.downcast_ref::<io::Error>().is_some_and(|error| {
        error.kind() == io::ErrorKind::InvalidData
            || error
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<Refusal>())
                .is_some_and(|refusal| !matches!(refusal, Refusal::NoDecoder(_)))
    });
    if lasting { UNPLAYABLE } else { 1 }
}

fn run(config: &Config, track: &mp4::Track) -> Result<(), Box<dyn Error>> {
    eprintln!(
        "video-wallpaper: {} ({:?} {}x{}, turned {} degrees{}, {} frames, {:.2} fps)",
        config.video.display(),
        track.codec,
        track.width,
        track.height,
        90 * u32::from(track.transform.turns),
        if track.transform.mirrored {
            " and mirrored"
        } else {
            ""
        },
        track.frames(),
        1.0 / track.frame_interval.as_secs_f64()
    );

    let connection = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<App>(&connection)?;
    let qh = queue.handle();
    let compositor: WlCompositor = globals.bind(&qh, 4..=6, ())?;
    let layer_shell: ZwlrLayerShellV1 = globals.bind(&qh, 1..=4, ())?;
    let viewporter: WpViewporter = globals.bind(&qh, 1..=1, ())?;
    let dmabuf: ZwpLinuxDmabufV1 = globals.bind(&qh, 3..=4, ())?;

    // Not every compositor can be told of a video's colors.
    let colors: Option<WpColorRepresentationManagerV1> = globals.bind(&qh, 1..=1, ()).ok();

    let mut app = App::new();
    for global in globals.contents().clone_list() {
        if global.interface == WlOutput::interface().name {
            app.add_output(globals.registry(), global.name, global.version, &qh);
        }
    }
    // Before version 4 the formats come as events and no card is named.
    let feedback = (dmabuf.version() >= 4).then(|| dmabuf.get_default_feedback(&qh, ()));
    queue.roundtrip(&mut app)?;
    if let Some(feedback) = feedback {
        feedback.destroy();
    }
    let linear = [DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_MOD_INVALID]
        .into_iter()
        .find(|modifier| app.nv12_modifiers.contains(modifier));

    let mut decoder = open_decoder(track, app.device, Need::Playback)?;
    let mut wallpaper: Option<Wallpaper> = None;
    let mut waiting = false;
    // Once the first frame tells.
    let mut layout: Option<Layout> = None;
    let mut buffers: HashMap<u32, WlBuffer> = HashMap::new();
    // Buffers the compositor holds.
    let mut shown: HashSet<u32> = HashSet::new();
    let mut ready: VecDeque<u32> = VecDeque::new();
    let timer = Timer::new()?;
    let mut next_due = Instant::now();
    let mut asked_at: Option<Instant> = None;
    let mut presented = 0u64;

    loop {
        if app.closed {
            // The screen went away. Its buffers count as free; new wl_buffers
            // keep a late release from being taken for a later frame's.
            wallpaper = None;
            for index in shown.drain() {
                if let Some(buffer) = buffers.remove(&index) {
                    buffer.destroy();
                }
                decoder.release(index)?;
            }
            // Releases already read name buffers just given back.
            app.released.clear();
            app.closed = false;
            app.size = None;
            app.configured = false;
            app.frame_wanted = true;
            asked_at = None;
        }
        // A released buffer is never read again until attached again.
        for index in app.released.drain(..) {
            if shown.remove(&index) {
                decoder.release(index)?;
            }
        }
        if wallpaper.is_none() {
            let output = match &config.output {
                Some(name) => app.output(name).cloned(),
                None => app
                    .outputs
                    .values()
                    .next()
                    .map(|(output, _)| output.clone()),
            };
            if let Some(output) = output {
                // Without a name the compositor picks the screen.
                let output = config.output.is_some().then_some(&output);
                let surface = compositor.create_surface(&qh, ());
                let viewport = viewporter.get_viewport(&surface, &qh, ());
                // Input belongs to the shell above.
                let no_input = compositor.create_region(&qh, ());
                surface.set_input_region(Some(&no_input));
                surface.set_buffer_transform(buffer_transform(track.transform));
                no_input.destroy();
                let layer = layer_shell.get_layer_surface(
                    &surface,
                    output,
                    Layer::Background,
                    "wallpaper".into(),
                    &qh,
                    (),
                );
                layer.set_anchor(Anchor::Top | Anchor::Bottom | Anchor::Left | Anchor::Right);
                layer.set_exclusive_zone(-1);
                surface.commit();
                wallpaper = Some(Wallpaper {
                    surface,
                    viewport,
                    representation: None,
                    layer,
                });
                waiting = false;
            } else if !waiting {
                eprintln!(
                    "video-wallpaper: waiting for {}",
                    config.output.as_deref().unwrap_or("a screen")
                );
                waiting = true;
            }
        }

        decoder.advance(track)?;
        while let Some(index) = decoder.next_frame(track)? {
            ready.push_back(index);
        }
        if layout.is_none()
            && let Some(&index) = ready.front()
        {
            eprintln!("video-wallpaper: {}", decoder.describe());
            let picture = decoder.picture(index);
            let modifier = picture.modifier.or(linear);
            if !modifier.is_some_and(|modifier| app.nv12_modifiers.contains(&modifier)) {
                return Err("the compositor does not take the decoder's NV12 buffers".into());
            }
            let [x, y, w, h] = picture.visible;
            let buffer = (x + w, y + h);
            let named = representation(picture.color.or(track.color), buffer)
                .filter(|named| app.matrices.contains(named));
            layout = Some(Layout {
                visible: track.transform.rectangle(picture.visible, buffer),
                named,
            });
        }

        if let (Some(wallpaper), Some(size), Some(Layout { visible, named })) =
            (&mut wallpaper, app.size, layout)
            && !app.configured
        {
            if let (Some(colors), Some((coefficients, range)), None) =
                (&colors, named, &wallpaper.representation)
            {
                let representation = colors.get_surface(&wallpaper.surface, &qh, ());
                representation.set_coefficients_and_range(coefficients, range);
                wallpaper.representation = Some(representation);
            }
            let [x, y, w, h] = cover(visible, size);
            wallpaper.viewport.set_source(x, y, w, h);
            wallpaper
                .viewport
                .set_destination(size.0 as i32, size.1 as i32);
            let opaque = compositor.create_region(&qh, ());
            opaque.add(0, 0, size.0 as i32, size.1 as i32);
            wallpaper.surface.set_opaque_region(Some(&opaque));
            opaque.destroy();
            app.configured = true;
            // A new size shows at once.
            app.frame_wanted = true;
        }

        // Present the next frame when the compositor wants one and its time
        // has come; otherwise wait for whichever is missing.
        let now = Instant::now();
        timer.set(None);
        if let Some(Wallpaper { surface, .. }) = &wallpaper
            && app.configured
            && app.frame_wanted
            && !ready.is_empty()
        {
            if now >= next_due {
                let index = ready.pop_front().unwrap();
                if let Some(waited) = asked_at.map(|asked| now.saturating_duration_since(asked))
                    && waited >= UNSEEN_AFTER
                {
                    eprintln!(
                        "video-wallpaper: shown again after {:.1} s, {presented} frames so far",
                        waited.as_secs_f64()
                    );
                }
                let buffer = buffers.entry(index).or_insert_with(|| {
                    let picture = decoder.picture(index);
                    let modifier = picture.modifier.or(linear).unwrap_or_default();
                    let params = dmabuf.create_params(&qh, ());
                    for (plane, at) in picture.planes.iter().zip(0..) {
                        params.add(
                            plane.fd,
                            at,
                            plane.offset,
                            plane.stride,
                            (modifier >> 32) as u32,
                            modifier as u32,
                        );
                    }
                    let [x, y, w, h] = picture.visible;
                    let buffer = params.create_immed(
                        (x + w) as i32,
                        (y + h) as i32,
                        DRM_FORMAT_NV12,
                        zwp_linux_buffer_params_v1::Flags::empty(),
                        &qh,
                        index,
                    );
                    params.destroy();
                    buffer
                });
                surface.attach(Some(buffer), 0, 0);
                shown.insert(index);
                surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
                surface.frame(&qh, ());
                surface.commit();
                presented += 1;
                app.frame_wanted = false;
                asked_at = Some(now);
                // A late frame restarts the clock instead of hurrying the
                // next ones: time stands still while nobody watches.
                next_due = if now.saturating_duration_since(next_due) > track.frame_interval {
                    now + track.frame_interval
                } else {
                    next_due + track.frame_interval
                };
            } else {
                timer.set(Some(next_due - now));
            }
        }

        connection.flush()?;
        if queue.dispatch_pending(&mut app)? > 0 {
            continue;
        }
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        let wayland_fd = guard.connection_fd().as_raw_fd();
        let mut fds = [
            libc::pollfd {
                fd: wayland_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: timer.0.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            decoder.poll().unwrap_or(libc::pollfd {
                // poll skips it.
                fd: -1,
                events: 0,
                revents: 0,
            }),
        ];
        // SAFETY: three valid pollfds.
        let polled = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, -1) };
        if polled < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::Interrupted {
                return Err(error.into());
            }
        }
        if fds[0].revents & libc::POLLIN != 0 {
            match guard.read() {
                Ok(_) => {}
                Err(wayland_client::backend::WaylandError::Io(error))
                    if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error.into()),
            }
        } else {
            drop(guard);
        }
        if fds[1].revents & libc::POLLIN != 0 {
            timer.drain();
        }
        queue.dispatch_pending(&mut app)?;
    }
}

#[cfg(test)]
mod tests {
    use super::{Coefficients, Range};
    use super::{cover, representation};
    use crate::mp4::{Color, Matrix};

    #[test]
    fn cover_crops_the_long_side() {
        // A 9:16 video on a 9:20 screen loses its sides.
        let [x, y, w, h] = cover([0, 0, 720, 1280], (432, 960));
        assert!((h - 1280.0).abs() < 1e-9);
        assert!((w - 576.0).abs() < 1e-9);
        assert!((x - 72.0).abs() < 1e-9 && y == 0.0);
    }

    #[test]
    fn colors_are_named_only_where_they_differ() {
        let color = |matrix, full_range| Color {
            matrix: Some(matrix),
            full_range: Some(full_range),
        };
        let hd = (1920, 1080);
        assert_eq!(representation(Color::default(), hd), None);
        assert_eq!(representation(color(Matrix::Bt709, false), hd), None);
        assert_eq!(
            representation(color(Matrix::Bt601, false), (640, 480)),
            None
        );
        assert_eq!(
            representation(color(Matrix::Bt601, false), hd),
            Some((Coefficients::Bt601, Range::Limited))
        );
        let full = Color {
            matrix: None,
            full_range: Some(true),
        };
        assert_eq!(
            representation(full, hd),
            Some((Coefficients::Bt709, Range::Full))
        );
    }
}
