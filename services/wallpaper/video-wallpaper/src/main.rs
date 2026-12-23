//! Plays a video, looped, as a background layer surface. The hardware
//! decoder writes each frame into a buffer the compositor samples as it is,
//! and a frame goes out only when the compositor asks for one: Denial asks
//! only while it shows the wallpaper, so a covered or dark wallpaper decodes
//! nothing.

mod decoder;
mod mp4;
mod v4l2;
#[cfg(target_arch = "x86_64")]
mod vaapi;

use std::collections::{HashMap, HashSet, VecDeque};
use std::error::Error;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer::{self, WlBuffer},
    wl_callback::{self, WlCallback},
    wl_compositor::WlCompositor,
    wl_output::{self, WlOutput},
    wl_region::WlRegion,
    wl_registry::{self, WlRegistry},
    wl_surface::WlSurface,
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, delegate_noop};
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

use decoder::Decoder;

const DRM_FORMAT_NV12: u32 = u32::from_le_bytes(*b"NV12");
const DRM_FORMAT_MOD_LINEAR: u64 = 0;
const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

/// A wait for the compositor this long means it stopped showing us.
const UNSEEN_AFTER: Duration = Duration::from_secs(1);

struct App {
    /// NV12 modifiers the compositor takes.
    nv12_modifiers: Vec<u64>,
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

delegate_noop!(App: ignore WlCompositor);
delegate_noop!(App: ignore WlSurface);
delegate_noop!(App: ignore WlRegion);
delegate_noop!(App: ZwlrLayerShellV1);
delegate_noop!(App: WpViewporter);
delegate_noop!(App: WpViewport);

struct Config {
    video: PathBuf,
    /// The connector of the screen to play on, such as DP-4; the
    /// compositor's choice when not given.
    output: Option<String>,
}

impl Config {
    /// `video-wallpaper FILE [OUTPUT]`, else the lines of
    /// `$XDG_CONFIG_HOME/denial/video-wallpaper.conf`.
    fn read() -> Result<Self, Box<dyn Error>> {
        let mut arguments = std::env::args_os().skip(1);
        if let Some(video) = arguments.next() {
            return Ok(Self {
                video: PathBuf::from(video),
                output: arguments
                    .next()
                    .map(|output| output.to_string_lossy().into()),
            });
        }
        let path = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
            .ok_or("no HOME")?
            .join("denial/video-wallpaper.conf");
        let text = std::fs::read_to_string(&path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        Self::parse(&text)
            .ok_or_else(|| format!("{}: no `video = PATH` line", path.display()).into())
    }

    fn parse(text: &str) -> Option<Self> {
        let value = |wanted: &str| {
            text.lines()
                .filter_map(|line| line.split_once('='))
                .find(|(key, _)| key.trim() == wanted)
                .map(|(_, value)| value.trim().trim_matches('"').to_owned())
        };
        Some(Self {
            video: PathBuf::from(value("video")?),
            output: value("output"),
        })
    }
}

/// The V4L2 decoder phones have, else the graphics card's VA-API.
fn open_decoder(
    track: &mp4::Track,
    device: Option<libc::dev_t>,
) -> Result<Box<dyn Decoder>, Box<dyn Error>> {
    if let Some(decoder) = v4l2::V4l2Decoder::open(track)? {
        return Ok(Box::new(decoder));
    }
    #[cfg(target_arch = "x86_64")]
    if let Some(device) = device {
        return Ok(Box::new(vaapi::VaapiDecoder::open(track, device)?));
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = device;
    Err("no hardware decoder takes this video".into())
}

/// The wallpaper's surface on one screen.
struct Wallpaper {
    surface: WlSurface,
    viewport: WpViewport,
    layer: ZwlrLayerSurfaceV1,
}

impl Drop for Wallpaper {
    fn drop(&mut self) {
        self.viewport.destroy();
        self.layer.destroy();
        self.surface.destroy();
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

fn main() {
    if let Err(error) = run() {
        eprintln!("video-wallpaper: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let config = Config::read()?;
    let path = &config.video;
    let track = mp4::Track::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    eprintln!(
        "video-wallpaper: {} ({:?} {}x{}, {} frames, {:.2} fps)",
        path.display(),
        track.codec,
        track.width,
        track.height,
        track.len(),
        1.0 / track.frame_interval.as_secs_f64()
    );

    let connection = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<App>(&connection)?;
    let qh = queue.handle();
    let compositor: WlCompositor = globals.bind(&qh, 4..=6, ())?;
    let layer_shell: ZwlrLayerShellV1 = globals.bind(&qh, 1..=4, ())?;
    let viewporter: WpViewporter = globals.bind(&qh, 1..=1, ())?;
    let dmabuf: ZwpLinuxDmabufV1 = globals.bind(&qh, 3..=4, ())?;

    let mut app = App {
        nv12_modifiers: Vec::new(),
        device: None,
        format_table: Vec::new(),
        outputs: HashMap::new(),
        size: None,
        configured: false,
        frame_wanted: true,
        released: Vec::new(),
        closed: false,
    };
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

    let mut decoder = open_decoder(&track, app.device)?;
    let mut wallpaper: Option<Wallpaper> = None;
    let mut waiting = false;
    let mut visible: Option<[u32; 4]> = None;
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

        decoder.advance(&track)?;
        while let Some(index) = decoder.next_frame()? {
            ready.push_back(index);
        }
        if visible.is_none()
            && let Some(&index) = ready.front()
        {
            let picture = decoder.picture(index);
            let modifier = picture.modifier.or(linear);
            if !modifier.is_some_and(|modifier| app.nv12_modifiers.contains(&modifier)) {
                return Err("the compositor does not take the decoder's NV12 buffers".into());
            }
            visible = Some(picture.visible);
        }

        if let (Some(wallpaper), Some(size), Some(visible)) = (&wallpaper, app.size, visible)
            && !app.configured
        {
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
    use super::{Config, cover};

    #[test]
    fn config_names_the_video_and_maybe_the_screen() {
        let config = Config::parse("video = \"/a b.mp4\"\noutput = DP-4\n").unwrap();
        assert_eq!(config.video.to_str(), Some("/a b.mp4"));
        assert_eq!(config.output.as_deref(), Some("DP-4"));
        assert!(Config::parse("video=/a.mp4").unwrap().output.is_none());
        assert!(Config::parse("output = DP-4").is_none());
    }

    #[test]
    fn cover_crops_the_long_side() {
        // A 9:16 video on a 9:20 screen loses its sides.
        let [x, y, w, h] = cover([0, 0, 720, 1280], (432, 960));
        assert!((h - 1280.0).abs() < 1e-9);
        assert!((w - 576.0).abs() < 1e-9);
        assert!((x - 72.0).abs() < 1e-9 && y == 0.0);
    }
}
