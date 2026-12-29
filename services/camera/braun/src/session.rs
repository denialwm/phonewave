//! One client's session, on a thread of its own: the camera it has open,
//! the preview rendered from every frame, auto exposure, white balance and
//! the focus sweep on it, and the bursts its photos are developed from.
//!
//! One camera streams at a time. The session that opens one last takes it:
//! the one streaming hears `Failed(0, ..)` and closes.

use std::fs::File;
use std::io::Write;
use std::ops::RangeInclusive;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::camera::{self, Camera, Facing, Lens};
use crate::device::Device;
use crate::exif::{ExifMetadata, GpsData};
use crate::flash::FlashLed;
use crate::gpu::Gpu;
use crate::isp::{self, Exposure, Rendering, Tone};
use crate::photo::{self, DevelopOptions, Group};
use crate::proto::{
    self, CaptureConfig, CaptureMode, FlashMode, FocusMode, Reply, Request, Shared, Telemetry,
    WbMode,
};

/// Frames the sensor takes to apply new exposure controls, plus one.
const SETTLE: usize = 3;
/// Auto exposure looks again after this many frames, once the last change
/// has landed.
const AE_EVERY: usize = 3;
/// Emit live telemetry every N frames (and immediately on control changes).
const TELEMETRY_EVERY: usize = 6;
/// Continuous AF: check scene stability every N frames, with cooldown so it
/// does not hunt.
const CAF_CHECK_EVERY: u64 = 6;
const CAF_COOLDOWN: Duration = Duration::from_secs(2);
/// The focus sweep: coarse over the whole travel, then fine around the
/// best coarse position. The steps are for a travel of `TRAVEL` positions
/// and scale with the lens's.
const COARSE: u32 = 80;
const FINE: u32 = 16;
const TRAVEL: u32 = 1023;
/// Frames the sweep waits for auto exposure to settle before it measures
/// anyway: frames on their way to a new exposure measure noise, not focus.
const SWEEP_HOLD: usize = 30;
/// Preview slots: one being written, one with the client, one spare.
const SLOTS: usize = 3;

/// Held by the session streaming.
static HARDWARE: Mutex<()> = Mutex::new(());
/// The session that should be streaming.
static WANTED: AtomicU64 = AtomicU64::new(0);
static SESSIONS: AtomicU64 = AtomicU64::new(1);
/// The cameras last found.
static FOUND: Mutex<Option<Arc<Vec<Arc<Camera>>>>> = Mutex::new(None);
/// Shared Vulkan compute context, initialized once on first camera open.
static GPU: OnceLock<Option<Arc<Gpu>>> = OnceLock::new();

/// Previews on the CPU only, never on Vulkan (braun --cpu); before any
/// camera opens.
pub fn cpu_only() {
    let _ = GPU.set(None);
}

fn gpu() -> Option<Arc<Gpu>> {
    GPU.get_or_init(|| match Gpu::new() {
        Ok(gpu) => {
            eprintln!(
                "braun: Vulkan compute ready on {} (dmabuf={})",
                gpu.device_name(),
                gpu.supports_dmabuf()
            );
            Some(gpu)
        }
        Err(reason) => {
            eprintln!("braun: Vulkan compute unavailable ({reason}); using CPU preview");
            None
        }
    })
    .clone()
}

/// The cameras there are. They are found once, and again when asked to
/// `refresh` or when none were: the camera drivers may load after braun.
pub fn cameras(refresh: bool) -> Arc<Vec<Arc<Camera>>> {
    let mut found = FOUND
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(cameras) = found
        .as_ref()
        .filter(|cameras| !refresh && !cameras.is_empty())
    {
        return cameras.clone();
    }
    let discovery = camera::discover();
    for camera in &discovery.cameras {
        eprintln!(
            "braun: {} ({}, {}): {}x{} {:?}, {:.3} us lines, {}..{} lines, gain to {}x{}{}{}",
            camera.id,
            camera.facing.name(),
            camera.role.map_or("no role", |role| role.name()),
            camera.width,
            camera.height,
            camera.bayer,
            camera.line_us,
            camera.min_lines,
            camera.max_lines,
            camera.max_gain,
            if camera.lens.is_some() { ", focus" } else { "" },
            if camera.ois.is_some() { ", ois" } else { "" },
            if camera.tuned { ", tuned" } else { "" },
        );
        for note in &camera.notes {
            eprintln!("braun: {}: {note}", camera.id);
        }
    }
    for skipped in &discovery.skipped {
        eprintln!("braun: skipped {skipped}");
    }
    let cameras = Arc::new(
        discovery
            .cameras
            .into_iter()
            .map(Arc::new)
            .collect::<Vec<_>>(),
    );
    *found = Some(cameras.clone());
    cameras
}

fn find(id: &str) -> Option<Arc<Camera>> {
    let have = |cameras: &[Arc<Camera>]| cameras.iter().find(|camera| camera.id == id).cloned();
    have(&cameras(false)).or_else(|| have(&cameras(true)))
}

/// Serves the client at the other end of `socket` until it leaves.
pub fn start(socket: OwnedFd) -> std::io::Result<()> {
    let session = Session {
        id: SESSIONS.fetch_add(1, Ordering::Relaxed),
        socket: Arc::new(socket),
        zoom: 1.0,
        ev: 0.0,
        meter_point: None,
        ae_lock: false,
        af_lock: false,
        awb_lock: false,
        manual_exposure_us: None,
        manual_gain: None,
        wb_mode: WbMode::Auto,
        focus_mode: FocusMode::Auto,
        capture_config: CaptureConfig::default(),
    };
    std::thread::Builder::new()
        .name(format!("session {}", session.id))
        .spawn(move || session.run())
        .map(drop)
}

fn sanitize_ev(ev: f32) -> f32 {
    if ev.is_finite() {
        ev.clamp(-3.0, 3.0)
    } else {
        0.0
    }
}

fn sanitize_point(point: Option<(f32, f32)>) -> Option<(f32, f32)> {
    point.and_then(|(x, y)| {
        (x.is_finite() && y.is_finite()).then_some((x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)))
    })
}

fn turn_point(mut x: f32, mut y: f32, from: u32, to: u32, mirror: bool) -> (f32, f32) {
    let turn = if mirror {
        from + 360 - to
    } else {
        to + 360 - from
    } % 360;
    for _ in 0..turn / 90 {
        (x, y) = (1.0 - y, x);
    }
    (x, y)
}

fn lens_position(lens: &Lens, normalized: f32) -> u32 {
    let start = *lens.travel.start() as f32;
    let end = *lens.travel.end() as f32;
    let t = if normalized.is_finite() {
        normalized.clamp(0.0, 1.0)
    } else {
        0.5
    };
    (start + t * (end - start)).round().clamp(start, end) as u32
}

fn lens_normalized(lens: &Lens, position: u32) -> f32 {
    let start = *lens.travel.start() as f32;
    let end = *lens.travel.end() as f32;
    let span = (end - start).max(1.0);
    ((position as f32 - start) / span).clamp(0.0, 1.0)
}

fn exposure_changed(a: Exposure, b: Exposure) -> bool {
    a.lines != b.lines || (a.gain - b.gain).abs() > 0.01 || (a.digital - b.digital).abs() > 0.01
}

fn is_low_light(exposure: Exposure) -> bool {
    exposure.gain >= 4.0 || exposure.digital > 1.05
}

/// Builds a scene-adaptive burst plan `(Exposure, frame_count)` and returns
/// `(groups, effective_base_exposure)`.
///
/// When the sensor supports `V4L2_CID_VBLANK`, `max_burst_lines` lets HDR and
/// Night bursts extend shutter time (up to ~125-200 ms with OIS) to absorb
/// digital gain with real optical exposure. Short highlight brackets (`0.25x`,
/// `1/16x`) are only taken when preview highlights are actually near clipping.
fn burst_plan(
    preview: Exposure,
    mode: CaptureMode,
    highlight_level: f32,
    max_burst_lines: u32,
    camera: &Camera,
) -> (Vec<(Exposure, usize)>, Exposure) {
    if mode == CaptureMode::Fast {
        return (vec![(preview, 1)], preview);
    }
    let preview_total = preview.total(camera);
    let preview_sensor = preview.on_sensor(camera);
    let primary = Exposure::of_max_lines(preview_total, max_burst_lines, camera);
    if mode == CaptureMode::Dro {
        return (vec![(primary, 2)], primary);
    }

    let night = mode == CaptureMode::Night;
    let frame_ms = (primary.lines as f32 * camera.line_us * 1e-3).max(8.0);
    let has_mid_hi = highlight_level >= 0.72;
    let has_strong_hi = highlight_level >= 0.90;

    let budget_ms = match (night, has_mid_hi, has_strong_hi) {
        (true, false, _) => 1800.0,
        (true, true, false) => 1500.0,
        (true, true, true) => 1300.0,
        (false, false, _) => 950.0,
        (false, true, false) => 750.0,
        (false, true, true) => 650.0,
    };
    let (min_n, max_n) = if night { (6, 16) } else { (4, 12) };
    let n_main = ((budget_ms / frame_ms).floor() as usize).clamp(min_n, max_n);

    let mut plan = Vec::with_capacity(3);
    plan.push((primary, n_main));

    if has_mid_hi {
        let primary_sensor = primary.on_sensor(camera);
        let short_target = (primary_sensor * 0.25).min(preview_sensor * 0.25);
        let short1 = Exposure::of(short_target, camera);
        if short1.on_sensor(camera) < primary_sensor * 0.75 {
            plan.push((short1, 4));
            if has_strong_hi {
                let short2 = Exposure::of(short_target * 0.25, camera);
                if short2.on_sensor(camera) < short1.on_sensor(camera) * 0.75 {
                    plan.push((short2, 4));
                }
            }
        }
    }

    (plan, primary)
}

/// Only the stream owns this connection. Closing it releases the orientation
/// claim. Populate the proxy cache once and read it without IPC per frame.
fn orientation() -> zbus::Result<zbus::blocking::Proxy<'static>> {
    let bus = zbus::blocking::connection::Builder::system()?
        .method_timeout(std::time::Duration::from_secs(2))
        .build()?;
    let sensors = zbus::blocking::Proxy::new_owned(
        bus,
        "org.steinerd",
        "/org/steinerd",
        "org.steinerd.Sensors1",
    )?;
    sensors.call::<_, _, ()>("Claim", &("orientation",))?;
    let _: String = sensors.get_property("Orientation")?;
    Ok(sensors)
}

/// The two cameras see a turn in opposite directions. Mirroring comes last.
fn rotation(mount: u32, facing: Facing, edge: &str) -> Option<u32> {
    let angle = match edge {
        "normal" => 0,
        "right-up" => 90,
        "bottom-up" => 180,
        "left-up" => 270,
        _ => return None,
    };
    match facing {
        Facing::Back => Some((mount + 360 - angle) % 360),
        Facing::Front => Some((mount + angle) % 360),
        Facing::External => None,
    }
}

#[test]
fn focus_tracks_the_same_cell_after_a_turn() {
    let lens = Lens {
        entity: String::new(),
        travel: 0..=1023,
        start: 511,
    };
    let mut active = Sweep::coarse(0.5, 0.5, &lens);
    active.x = 0.25;
    active.y = 0.5;
    active.turn(270, 180, false);
    assert_eq!((active.x, active.y), (0.5, 0.75));
    active.turn(90, 0, true);
    assert_eq!((active.x, active.y), (0.25, 0.5));
}

#[test]
fn portrait_and_both_landscapes() {
    for (edge, back, front) in [
        ("normal", 270, 90),
        ("right-up", 180, 180),
        ("bottom-up", 90, 270),
        ("left-up", 0, 0),
    ] {
        assert_eq!(rotation(270, Facing::Back, edge), Some(back));
        assert_eq!(rotation(90, Facing::Front, edge), Some(front));
    }
    assert_eq!(rotation(270, Facing::Back, "undefined"), None);
    assert_eq!(rotation(0, Facing::External, "left-up"), None);
}

#[test]
fn lens_position_round_trip_and_modes() {
    let lens = Lens {
        entity: String::new(),
        travel: 440..=820,
        start: 489,
    };
    assert_eq!(lens_position(&lens, 0.0), 440);
    assert_eq!(lens_position(&lens, 1.0), 820);
    assert_eq!(lens_position(&lens, -0.5), 440);
    assert_eq!(lens_position(&lens, 2.0), 820);
    let mid = lens_position(&lens, 0.5);
    assert!((lens_normalized(&lens, mid) - 0.5).abs() < 0.01);
    assert!(!is_low_light(Exposure {
        lines: 100,
        gain: 2.0,
        digital: 1.0,
    }));
    assert!(is_low_light(Exposure {
        lines: 100,
        gain: 4.0,
        digital: 1.0,
    }));
    assert!(is_low_light(Exposure {
        lines: 100,
        gain: 1.0,
        digital: 1.2,
    }));
}

struct Sweep {
    x: f32,
    y: f32,
    positions: Vec<u32>,
    next: usize,
    /// Frames to skip before the next measurement.
    wait: usize,
    scores: Vec<(u32, f32)>,
    /// Frames held back while auto exposure moved.
    held: usize,
    fine: bool,
    travel: RangeInclusive<u32>,
    coarse_step: u32,
    fine_step: u32,
}

impl Sweep {
    /// Keep a tap on the same part of the sensor during a turn.
    fn turn(&mut self, from: u32, to: u32, mirror: bool) {
        (self.x, self.y) = turn_point(self.x, self.y, from, to, mirror);
    }

    fn coarse(x: f32, y: f32, lens: &Lens) -> Self {
        let span = lens.travel.end() - lens.travel.start();
        let coarse_step = (COARSE * span / TRAVEL).max(1);
        Self {
            x,
            y,
            positions: lens.travel.clone().step_by(coarse_step as usize).collect(),
            next: 0,
            wait: 0,
            scores: Vec::new(),
            held: 0,
            fine: false,
            travel: lens.travel.clone(),
            coarse_step,
            fine_step: (FINE * span / TRAVEL).max(1),
        }
    }
}

/// Why streaming stopped.
enum Stop {
    Open(String),
    Close,
    Gone,
}

struct Session {
    id: u64,
    socket: Arc<OwnedFd>,
    zoom: f32,
    ev: f32,
    meter_point: Option<(f32, f32)>,
    ae_lock: bool,
    af_lock: bool,
    awb_lock: bool,
    manual_exposure_us: Option<u32>,
    manual_gain: Option<f32>,
    wb_mode: WbMode,
    focus_mode: FocusMode,
    capture_config: CaptureConfig,
}

/// Sends `reply` on `socket`; a client that left hears nothing.
fn tell(socket: &OwnedFd, reply: &Reply) {
    let _ = proto::send(socket.as_fd(), &reply.encode(), &[]);
}

impl Session {
    /// The client's next request, or `None` once it has left. Without
    /// `wait`, `Ok(None)` when it has said nothing.
    fn next(&self, wait: bool) -> Result<Option<(Request, Vec<OwnedFd>)>, ()> {
        loop {
            match proto::recv(self.socket.as_fd(), wait) {
                Ok(Some((bytes, fds))) => match Request::decode(&bytes) {
                    Some(request) => return Ok(Some((request, fds))),
                    None => eprintln!("braun: session {}: a message braun does not know", self.id),
                },
                Ok(None) => return Ok(None),
                Err(_) => return Err(()),
            }
        }
    }

    fn run(mut self) {
        let mut open = None;
        loop {
            let request = match open.take() {
                Some(id) => Request::Open(id),
                None => match self.next(true) {
                    Ok(Some((request, _))) => request,
                    Ok(None) => continue,
                    Err(()) => return,
                },
            };
            match request {
                Request::Open(id) => match self.stream(&id) {
                    Ok(Stop::Open(next)) => open = Some(next),
                    Ok(Stop::Close) => {}
                    Ok(Stop::Gone) => return,
                    Err(error) => {
                        eprintln!("braun: session {}: {error}", self.id);
                        tell(&self.socket, &Reply::Failed(0, error));
                    }
                },
                Request::Zoom(zoom) => self.zoom = zoom,
                Request::SetEv(ev) => self.ev = sanitize_ev(ev),
                Request::Meter(point) => self.meter_point = sanitize_point(point),
                Request::SetLocks { ae, af, awb } => {
                    self.ae_lock = ae;
                    self.af_lock = af;
                    self.awb_lock = awb;
                }
                Request::SetManualExposure { exposure_us, gain } => {
                    self.manual_exposure_us = exposure_us.filter(|&us| us > 0);
                    self.manual_gain = gain.filter(|g| g.is_finite() && *g > 0.0);
                }
                Request::SetWhiteBalance(mode) => self.wb_mode = mode,
                Request::SetFocusMode(mode) => self.focus_mode = mode,
                Request::SetCapture(config) => self.capture_config = config,
                Request::Shoot(shot, _) => tell(
                    &self.socket,
                    &Reply::Failed(shot, "no camera is open".into()),
                ),
                Request::Close | Request::Focus(..) | Request::Release(_) => {}
            }
        }
    }

    /// Streams camera `id` until the client asks for another, closes it or
    /// leaves, or another session takes the camera.
    fn stream(&mut self, id: &str) -> Result<Stop, String> {
        WANTED.store(self.id, Ordering::SeqCst);
        let _hardware = HARDWARE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let camera = find(id).ok_or_else(|| format!("no camera {id}"))?;
        let failed = |error: std::io::Error| format!("{}: {error}", camera.name);
        let gpu = gpu();
        let gpu_dmabuf = gpu.as_ref().is_some_and(|gpu| gpu.supports_dmabuf());
        let mut device = Device::open(camera.clone(), gpu_dmabuf).map_err(failed)?;
        let mut gpu_session = gpu.as_ref().and_then(|gpu| {
            match gpu.open_session(
                &camera,
                device.stride(),
                &device.dmabufs(),
                device.max_frame_bytes(),
            ) {
                Ok(session) => Some(session),
                Err(error) => {
                    eprintln!(
                        "braun: {}: GPU session failed ({error}); using CPU",
                        camera.id
                    );
                    None
                }
            }
        });
        // Hardware flash LED is only associated with rear-facing cameras.
        // Dropping `flash_led` on stream exit always turns the LED off.
        let mut flash_led = (camera.facing == Facing::Back)
            .then(FlashLed::discover)
            .flatten();
        if self.capture_config.flash == FlashMode::Torch
            && let Some(led) = &mut flash_led
        {
            let _ = led.set_torch(true);
        }

        let mut exposure = Exposure::of(20_000.0, &camera);
        if self.manual_exposure_us.is_some() || self.manual_gain.is_some() {
            exposure =
                isp::manual_exposure(self.manual_exposure_us, self.manual_gain, exposure, &camera);
        }
        device
            .expose(exposure.lines, exposure.gain)
            .map_err(failed)?;
        let mut rendering = Rendering::neutral(&camera.colour);
        match crate::profile::processing(&camera.id) {
            Ok(Some(processing)) => rendering.processing = processing,
            Ok(None) => {}
            Err(error) => eprintln!("braun: {error}: ignoring processing settings"),
        }
        if let Some(ct) = self.wb_mode.kelvin() {
            isp::balance_manual(ct, &mut rendering, &camera.colour, exposure.digital);
        }
        let (mut focus, mut sweep) = match (&camera.lens, self.focus_mode) {
            (Some(lens), FocusMode::Manual(t)) => (lens_position(lens, t), None),
            (Some(lens), FocusMode::Infinity) => (*lens.travel.start(), None),
            (Some(lens), FocusMode::Macro) => (*lens.travel.end(), None),
            (Some(lens), FocusMode::Auto | FocusMode::Continuous) => (
                lens.start,
                (!self.af_lock).then(|| Sweep::coarse(0.5, 0.5, lens)),
            ),
            (None, _) => (0, None),
        };
        device.focus(focus).map_err(failed)?;

        let slot_bytes = isp::largest_preview(&camera);
        let mut shared = Shared::create(SLOTS * slot_bytes).map_err(failed)?;
        let mut held = [false; SLOTS];
        let sensors = if camera.facing != Facing::External && crate::profile::follow_orientation() {
            orientation()
                .map_err(|e| eprintln!("braun: orientation unavailable: {e}"))
                .ok()
        } else {
            None
        };
        let mut announced = None;
        let tone = Tone::new();
        let mut since_exposure = 0;
        // Auto exposure has had a look with nothing to change.
        let mut settled =
            self.ae_lock || (self.manual_exposure_us.is_some() && self.manual_gain.is_some());
        // Photos asked for while the lens is still focusing.
        let mut shots = Vec::new();
        let mut sequence = 0u64;
        let mut telemetry_frames = 0usize;
        let mut telemetry_dirty = true;
        let mut caf_baseline: Option<(f32, f32)> = None;
        let mut caf_last_sweep = Instant::now();
        let mut last_high: f32 = 0.0;
        loop {
            if WANTED.load(Ordering::SeqCst) != self.id {
                tell(
                    &self.socket,
                    &Reply::Failed(0, "another app took the camera".into()),
                );
                return Ok(Stop::Close);
            }
            if let Some(sensors) = &sensors
                && let Ok(Some(edge)) = sensors.cached_property::<String>("Orientation")
                && let Some(turn) = rotation(camera.rotation, camera.facing, &edge)
                && turn != device.camera.rotation
            {
                // Keep the cached mount and any photo being developed immutable.
                if let Some(active) = &mut sweep {
                    active.turn(device.camera.rotation, turn, camera.mirror);
                }
                if let Some((mx, my)) = self.meter_point {
                    self.meter_point = Some(turn_point(
                        mx,
                        my,
                        device.camera.rotation,
                        turn,
                        camera.mirror,
                    ));
                }
                Arc::make_mut(&mut device.camera).rotation = turn;
            }
            let view = device.camera.clone();
            let (width, height) = view.upright();
            if announced != Some((width, height)) {
                // Only the aspect changed. Reuse the mapping and keep held slots.
                let opened = Reply::Opened {
                    width,
                    height,
                    lens: camera.lens.is_some(),
                    slots: SLOTS as u32,
                    slot_bytes: slot_bytes as u32,
                };
                if proto::send(self.socket.as_fd(), &opened.encode(), &[shared.fd()]).is_err() {
                    return Ok(Stop::Gone);
                }
                announced = Some((width, height));
                telemetry_dirty = true;
            }
            loop {
                let (request, fds) = match self.next(false) {
                    Ok(Some(next)) => next,
                    Ok(None) => break,
                    Err(()) => return Ok(Stop::Gone),
                };
                match request {
                    Request::Open(next) if next != id => return Ok(Stop::Open(next)),
                    Request::Open(_) => {}
                    Request::Close => return Ok(Stop::Close),
                    Request::Zoom(zoom) => self.zoom = zoom,
                    Request::Focus(x, y) => {
                        if !self.af_lock
                            && matches!(self.focus_mode, FocusMode::Auto | FocusMode::Continuous)
                            && let Some(lens) = &camera.lens
                        {
                            let x = if x.is_finite() {
                                x.clamp(0.0, 1.0)
                            } else {
                                0.5
                            };
                            let y = if y.is_finite() {
                                y.clamp(0.0, 1.0)
                            } else {
                                0.5
                            };
                            sweep = Some(Sweep::coarse(x, y, lens));
                            caf_baseline = None;
                            telemetry_dirty = true;
                        }
                    }
                    Request::Release(slot) => {
                        if let Some(held) = held.get_mut(slot as usize) {
                            *held = false;
                        }
                    }
                    Request::Shoot(shot, size) => shots.push((shot, size, fds)),
                    Request::SetEv(ev) => {
                        self.ev = sanitize_ev(ev);
                        since_exposure = AE_EVERY;
                        telemetry_dirty = true;
                    }
                    Request::Meter(point) => {
                        self.meter_point = sanitize_point(point);
                        since_exposure = AE_EVERY;
                        telemetry_dirty = true;
                    }
                    Request::SetLocks { ae, af, awb } => {
                        self.ae_lock = ae;
                        self.af_lock = af;
                        self.awb_lock = awb;
                        if af {
                            sweep = None;
                        }
                        if ae {
                            settled = true;
                        } else {
                            since_exposure = AE_EVERY;
                        }
                        telemetry_dirty = true;
                    }
                    Request::SetManualExposure { exposure_us, gain } => {
                        self.manual_exposure_us = exposure_us.filter(|&us| us > 0);
                        self.manual_gain = gain.filter(|g| g.is_finite() && *g > 0.0);
                        if self.manual_exposure_us.is_some() || self.manual_gain.is_some() {
                            let next = isp::manual_exposure(
                                self.manual_exposure_us,
                                self.manual_gain,
                                exposure,
                                &camera,
                            );
                            if exposure_changed(exposure, next) {
                                exposure = next;
                                device
                                    .expose(exposure.lines, exposure.gain)
                                    .map_err(failed)?;
                                since_exposure = 0;
                            }
                            if self.manual_exposure_us.is_some() && self.manual_gain.is_some() {
                                settled = true;
                            }
                        } else {
                            since_exposure = AE_EVERY;
                        }
                        telemetry_dirty = true;
                    }
                    Request::SetWhiteBalance(mode) => {
                        self.wb_mode = mode;
                        if let Some(ct) = mode.kelvin() {
                            isp::balance_manual(
                                ct,
                                &mut rendering,
                                &camera.colour,
                                exposure.digital,
                            );
                        }
                        telemetry_dirty = true;
                    }
                    Request::SetFocusMode(mode) => {
                        self.focus_mode = mode;
                        if let Some(lens) = &camera.lens {
                            match mode {
                                FocusMode::Manual(t) => {
                                    sweep = None;
                                    focus = lens_position(lens, t);
                                    device.focus(focus).map_err(failed)?;
                                }
                                FocusMode::Infinity => {
                                    sweep = None;
                                    focus = *lens.travel.start();
                                    device.focus(focus).map_err(failed)?;
                                }
                                FocusMode::Macro => {
                                    sweep = None;
                                    focus = *lens.travel.end();
                                    device.focus(focus).map_err(failed)?;
                                }
                                FocusMode::Auto | FocusMode::Continuous => {
                                    if !self.af_lock {
                                        sweep = Some(Sweep::coarse(0.5, 0.5, lens));
                                        caf_baseline = None;
                                    }
                                }
                            }
                        }
                        telemetry_dirty = true;
                    }
                    Request::SetCapture(config) => {
                        let prev_flash = self.capture_config.flash;
                        self.capture_config = config;
                        if let Some(led) = &mut flash_led {
                            if config.flash == FlashMode::Torch && prev_flash != FlashMode::Torch {
                                let _ = led.set_torch(true);
                            } else if config.flash != FlashMode::Torch
                                && prev_flash == FlashMode::Torch
                            {
                                let _ = led.set_torch(false);
                            }
                        }
                        telemetry_dirty = true;
                    }
                }
            }
            // A photo waits for the focus sweep: it is taken at the lens's
            // sharpest position.
            if sweep.is_none() {
                for (shot, size, fds) in shots.drain(..) {
                    self.shoot(
                        shot,
                        size,
                        fds,
                        &mut device,
                        exposure,
                        last_high,
                        &rendering,
                        &mut flash_led,
                    )
                    .map_err(failed)?;
                    // Back to the preview's exposure.
                    device
                        .expose(exposure.lines, exposure.gain)
                        .map_err(failed)?;
                    since_exposure = 0;
                }
            }

            let frame = device.latest_frame().map_err(failed)?;
            let mut cpu_preview = None;
            let (bgra, pw, ph, stats) = if let Some(gs) = &mut gpu_session {
                match gs.preview(
                    frame.index,
                    frame.data,
                    &view,
                    &rendering,
                    exposure.gain,
                    exposure.digital,
                    self.zoom,
                ) {
                    Ok(result) => result,
                    Err(error) => {
                        eprintln!(
                            "braun: {}: GPU preview failed ({error}); falling back to CPU",
                            camera.id
                        );
                        gpu_session = None;
                        let (preview, stats) = isp::preview(
                            frame.data,
                            frame.stride,
                            &view,
                            &rendering,
                            exposure.gain,
                            exposure.digital,
                            self.zoom,
                            &tone,
                        );
                        let (w, h) = (preview.width, preview.height);
                        let preview = cpu_preview.insert(preview);
                        (preview.bgra.as_slice(), w, h, stats)
                    }
                }
            } else {
                let (preview, stats) = isp::preview(
                    frame.data,
                    frame.stride,
                    &view,
                    &rendering,
                    exposure.gain,
                    exposure.digital,
                    self.zoom,
                    &tone,
                );
                let (w, h) = (preview.width, preview.height);
                let preview = cpu_preview.insert(preview);
                (preview.bgra.as_slice(), w, h, stats)
            };

            last_high = stats.high;
            let full_manual = self.manual_exposure_us.is_some() && self.manual_gain.is_some();
            if self.ae_lock || full_manual {
                settled = true;
            } else {
                since_exposure += 1;
                if since_exposure >= AE_EVERY {
                    let spot_luma = self
                        .meter_point
                        .and_then(|(mx, my)| isp::spot_luminance(bgra, pw, ph, mx, my));
                    match isp::meter_with_ev(&stats, exposure, &camera, self.ev, spot_luma) {
                        Some(auto_next) => {
                            let next = if self.manual_exposure_us.is_some()
                                || self.manual_gain.is_some()
                            {
                                isp::manual_exposure(
                                    self.manual_exposure_us,
                                    self.manual_gain,
                                    auto_next,
                                    &camera,
                                )
                            } else {
                                auto_next
                            };
                            if exposure_changed(exposure, next) {
                                exposure = next;
                                device
                                    .expose(exposure.lines, exposure.gain)
                                    .map_err(failed)?;
                                since_exposure = 0;
                                settled = false;
                            } else {
                                settled = true;
                            }
                        }
                        None => settled = true,
                    }
                }
            }
            if !self.awb_lock {
                if let Some(ct) = self.wb_mode.kelvin() {
                    isp::balance_manual(ct, &mut rendering, &camera.colour, exposure.digital);
                } else {
                    isp::balance(&stats, &mut rendering, &camera.colour, exposure.digital);
                }
            }
            if let Some(active) = &mut sweep {
                if !settled && active.held < SWEEP_HOLD {
                    active.held += 1;
                } else if step_sweep(active, bgra, pw, ph, &device, &mut focus).map_err(failed)? {
                    sweep = None;
                    caf_last_sweep = Instant::now();
                    caf_baseline = None;
                    telemetry_dirty = true;
                }
            } else if self.focus_mode == FocusMode::Continuous
                && !self.af_lock
                && settled
                && shots.is_empty()
                && sequence.is_multiple_of(CAF_CHECK_EVERY)
                && let Some(lens) = &camera.lens
            {
                let sharp = isp::sharpness_slice(bgra, pw, ph, 0.5, 0.5);
                let luma = stats.mean;
                match caf_baseline {
                    None => caf_baseline = Some((sharp, luma)),
                    Some((base_sharp, base_luma)) => {
                        let sharp_changed = sharp < base_sharp * 0.70 || sharp > base_sharp * 1.45;
                        let luma_changed = (luma - base_luma).abs() > base_luma.max(0.02) * 0.25;
                        if (sharp_changed || luma_changed)
                            && caf_last_sweep.elapsed() >= CAF_COOLDOWN
                        {
                            sweep = Some(Sweep::coarse(0.5, 0.5, lens));
                            caf_baseline = None;
                            caf_last_sweep = Instant::now();
                            telemetry_dirty = true;
                        }
                    }
                }
            }
            // A client still reading every slot misses this frame.
            if let Some(slot) = held.iter().position(|held| !held)
                && shared.write(slot * slot_bytes, bgra)
            {
                held[slot] = true;
                sequence += 1;
                let frame = Reply::Frame {
                    slot: slot as u32,
                    width: pw as u32,
                    height: ph as u32,
                    sequence,
                };
                if proto::send(self.socket.as_fd(), &frame.encode(), &[]).is_err() {
                    return Ok(Stop::Gone);
                }
            }
            telemetry_frames += 1;
            if telemetry_dirty || telemetry_frames >= TELEMETRY_EVERY {
                let telemetry = Reply::Telemetry(Telemetry {
                    exposure_us: (exposure.lines as f32 * camera.line_us).round().max(1.0) as u32,
                    gain: exposure.gain,
                    digital_gain: exposure.digital,
                    wb_kelvin: rendering.ct.round().clamp(1000.0, 20_000.0) as u32,
                    focus_pos: camera
                        .lens
                        .as_ref()
                        .map_or(0.0, |lens| lens_normalized(lens, focus)),
                    focusing: sweep.is_some(),
                    ae_locked: self.ae_lock,
                    af_locked: self.af_lock,
                    awb_locked: self.awb_lock,
                    ev: self.ev,
                    min_exposure_us: (camera.min_lines as f32 * camera.line_us).round().max(1.0)
                        as u32,
                    max_exposure_us: (camera.max_lines as f32 * camera.line_us).round().max(1.0)
                        as u32,
                    max_gain: camera.max_gain,
                    has_flash: flash_led.is_some(),
                    low_light: is_low_light(exposure),
                });
                if proto::send(self.socket.as_fd(), &telemetry.encode(), &[]).is_err() {
                    return Ok(Stop::Gone);
                }
                telemetry_dirty = false;
                telemetry_frames = 0;
            }
        }
    }

    /// Takes photo `shot`: handles hardware flash strobe, captures optional
    /// DNG / raw dump frame and the exposure burst, and develops them on a
    /// background thread into the client's files.
    #[allow(clippy::too_many_arguments)]
    fn shoot(
        &self,
        shot: u32,
        size: Option<(u32, u32)>,
        fds: Vec<OwnedFd>,
        device: &mut Device,
        exposure: Exposure,
        highlight_level: f32,
        rendering: &Rendering,
        flash_led: &mut Option<FlashLed>,
    ) -> std::io::Result<()> {
        let mut files: Vec<File> = fds.into_iter().map(File::from).collect();
        let (jpeg, dng, raw_dump) = match files.len() {
            0 => {
                tell(
                    &self.socket,
                    &Reply::Failed(shot, "no file for the photo".into()),
                );
                return Ok(());
            }
            1 => (files.remove(0), None, None),
            2 => {
                let jpeg = files.remove(0);
                let dng = files.remove(0);
                (jpeg, Some(dng), None)
            }
            3 => {
                let jpeg = files.remove(0);
                let raw = files.remove(0);
                let notes = files.remove(0);
                (jpeg, None, Some((raw, notes)))
            }
            _ => {
                let jpeg = files.remove(0);
                let dng = files.remove(0);
                let raw = files.remove(0);
                let notes = files.remove(0);
                (jpeg, Some(dng), Some((raw, notes)))
            }
        };

        let has_flash = flash_led.is_some();
        let want_strobe = has_flash
            && match self.capture_config.flash {
                FlashMode::On => true,
                FlashMode::Auto => is_low_light(exposure),
                FlashMode::Off | FlashMode::Torch => false,
            };
        let mut strobe_fired = false;
        if want_strobe && let Some(led) = flash_led.as_mut() {
            match led.strobe_on() {
                Ok(()) => {
                    strobe_fired = true;
                    for _ in 0..2 {
                        let _ = device.frame();
                    }
                }
                Err(error) => eprintln!("braun: flash strobe failed: {error}"),
            }
        }
        let flash_fired =
            strobe_fired || (has_flash && self.capture_config.flash == FlashMode::Torch);

        let capture_result: std::io::Result<(Option<Vec<u8>>, Vec<Group>, Exposure)> = (|| {
            let raw_frame = if dng.is_some() {
                Some(device.frame()?.data.to_vec())
            } else {
                None
            };
            let (groups, burst_exp) = if self.capture_config.mode == CaptureMode::Fast
                && let Some(ref rf) = raw_frame
            {
                (
                    vec![Group {
                        exposure: exposure.on_sensor(&device.camera),
                        frames: vec![rf.clone()],
                    }],
                    exposure,
                )
            } else {
                burst(device, exposure, self.capture_config.mode, highlight_level)?
            };
            Ok((raw_frame, groups, burst_exp))
        })();
        if strobe_fired && let Some(led) = flash_led.as_mut() {
            let _ = led.strobe_off();
        }
        let (raw_frame, groups, burst_exp) = capture_result?;

        tell(&self.socket, &Reply::Captured(shot));
        let camera = device.camera.clone();
        let stride = device.stride();
        let socket = self.socket.clone();
        let mut rendering = *rendering;
        // Recompute lens shading strength for the burst's lower digital gain
        // when VBLANK extended real optical exposure.
        rendering.shading = isp::shading_at(&camera.colour, rendering.light, burst_exp.digital);
        let base = burst_exp.on_sensor(&camera);
        let zoom = self.zoom;
        // SAFETY: libc::time with a null pointer returns the current Unix timestamp.
        let now_secs = unsafe { libc::time(std::ptr::null_mut()) } as i64;
        let (upright_w, upright_h) = camera.upright();
        let meta = ExifMetadata {
            make: "Denial OS".into(),
            model: camera.name.clone(),
            software: "Denial Camera (braun)".into(),
            timestamp_secs: Some(now_secs),
            exposure_us: burst_exp.lines as f32 * camera.line_us,
            iso: (burst_exp.gain * burst_exp.digital * 100.0)
                .round()
                .max(1.0) as u32,
            ev_bias: self.ev,
            wb_auto: self.wb_mode == WbMode::Auto && !self.awb_lock,
            wb_kelvin: Some(rendering.ct.round().clamp(1000.0, 20_000.0) as u32),
            digital_zoom: zoom.max(1.0),
            flash_fired,
            width: upright_w,
            height: upright_h,
            gps: self.capture_config.gps.map(|g| GpsData {
                latitude: g.latitude,
                longitude: g.longitude,
                altitude: g.altitude,
                timestamp: g.timestamp,
            }),
        };
        let options = DevelopOptions {
            quality: self.capture_config.jpeg_quality,
            mirror: camera.mirror && self.capture_config.mirror_photo,
            dro: self.capture_config.mode == CaptureMode::Dro,
            exif: Some(meta.clone()),
            sensor_gain: burst_exp.gain,
            gpu: gpu(),
        };
        let mode = self.capture_config.mode;
        std::thread::spawn(move || {
            let result: Result<(), String> = (|| {
                if let Some((raw_file, notes_file)) = raw_dump {
                    write_raw_dump(
                        &groups, stride, &camera, raw_file, notes_file, burst_exp, base, mode,
                        &rendering,
                    )
                    .map_err(|error| format!("writing raw dump: {error}"))?;
                }
                if let (Some(raw_bytes), Some(dng_file)) = (&raw_frame, dng) {
                    let mut dng_out = std::io::BufWriter::new(dng_file);
                    crate::dng::write_dng(
                        raw_bytes,
                        stride,
                        &camera,
                        exposure,
                        &rendering,
                        &meta,
                        &mut dng_out,
                    )
                    .and_then(|()| dng_out.flush())
                    .map_err(|error| format!("writing DNG: {error}"))?;
                }
                photo::develop_with_options(
                    &groups,
                    &camera,
                    stride,
                    base,
                    burst_exp.digital,
                    zoom,
                    size,
                    &rendering,
                    &options,
                    jpeg,
                )
                .map_err(|error| format!("developing the photo: {error}"))
            })();
            let reply = match result {
                Ok(()) => Reply::Saved(shot),
                Err(error) => Reply::Failed(shot, error),
            };
            tell(&socket, &reply);
        });
        Ok(())
    }
}

/// Measures the frame for the sweep and moves the lens on; true once the
/// lens is at the sharpest position found.
fn step_sweep(
    sweep: &mut Sweep,
    bgra: &[u8],
    width: usize,
    height: usize,
    device: &Device,
    focus: &mut u32,
) -> std::io::Result<bool> {
    if sweep.wait > 0 {
        sweep.wait -= 1;
        return Ok(false);
    }
    if sweep.next > 0 {
        let at = sweep.positions[sweep.next - 1];
        sweep.scores.push((
            at,
            isp::sharpness_slice(bgra, width, height, sweep.x, sweep.y),
        ));
    }
    if sweep.next == sweep.positions.len() {
        let best = sweep
            .scores
            .iter()
            .fold((sweep.positions[0], f32::MIN), |a, &b| {
                if b.1 > a.1 { b } else { a }
            })
            .0;
        if sweep.fine {
            *focus = best;
            device.focus(best)?;
            return Ok(true);
        }
        sweep.fine = true;
        let start = best
            .saturating_sub(sweep.coarse_step / 2)
            .max(*sweep.travel.start());
        let end = (best + sweep.coarse_step / 2).min(*sweep.travel.end());
        sweep.positions = (start..=end).step_by(sweep.fine_step as usize).collect();
        sweep.scores.clear();
        sweep.next = 0;
    }
    let at = sweep.positions[sweep.next];
    device.focus(at)?;
    *focus = at;
    sweep.next += 1;
    // The frame being exposed while the lens moves is soft; measure the next.
    sweep.wait = 1;
    Ok(false)
}

/// Takes the scene-adaptive bracketed burst for `mode`, extending `VBLANK`
/// when available to collect longer real optical exposures in low light.
fn burst(
    device: &mut Device,
    exposure: Exposure,
    mode: CaptureMode,
    highlight_level: f32,
) -> std::io::Result<(Vec<Group>, Exposure)> {
    let camera = device.camera.clone();
    let max_burst_lines = device.max_burst_lines(mode == CaptureMode::Night);
    let (plan, burst_exp) = burst_plan(exposure, mode, highlight_level, max_burst_lines, &camera);
    let mut groups = Vec::with_capacity(plan.len());
    let mut applied = (exposure.lines, exposure.gain);
    for (group_exposure, count) in plan {
        if group_exposure.lines != applied.0 || (group_exposure.gain - applied.1).abs() > 0.01 {
            device.expose(group_exposure.lines, group_exposure.gain)?;
            applied = (group_exposure.lines, group_exposure.gain);
            for _ in 0..SETTLE {
                device.frame()?;
            }
        }
        let mut frames = Vec::with_capacity(count);
        for _ in 0..count {
            frames.push(device.frame()?.data.to_vec());
        }
        groups.push(Group {
            exposure: group_exposure.on_sensor(&camera),
            frames,
        });
    }
    Ok((groups, burst_exp))
}

/// Writes every frame of the captured burst to `raw` (concatenated raw frames
/// as the sensor sends them) and the full capture/group metadata to `notes`.
/// Single-frame readers that read the first `stride * height` bytes remain
/// compatible; `braunctl develop` replays the entire multi-group burst.
#[allow(clippy::too_many_arguments)]
fn write_raw_dump(
    groups: &[Group],
    stride: usize,
    camera: &Camera,
    raw: File,
    mut notes: File,
    exposure: Exposure,
    base: f32,
    mode: CaptureMode,
    rendering: &Rendering,
) -> std::io::Result<()> {
    let mut raw_out = std::io::BufWriter::with_capacity(256 * 1024, raw);
    for group in groups {
        for frame in &group.frames {
            raw_out.write_all(frame)?;
        }
    }
    raw_out.flush()?;
    let pipeline = match camera.pipeline {
        crate::camera::Pipeline::QcomCamss => "qcom",
        crate::camera::Pipeline::MtkSeninf { .. } => "mtk",
    };
    let mode_name = match mode {
        CaptureMode::Hdr => "hdr",
        CaptureMode::Fast => "fast",
        CaptureMode::Dro => "dro",
        CaptureMode::Night => "night",
    };
    let mut text = format!(
        "sensor {}\ncamera_id {}\nwidth {}\nheight {}\nstride {}\nbayer {:?}\nblack {}\nclip {}\nrotation {}\npipeline {}\nmode {}\nbase_exposure {}\nlines {}\ngain {}\ndigital {}\nexposure_us {}\nwb {} {} {}\nlight {}\nct {}\nccm {}\n",
        camera.name,
        camera.id,
        camera.width,
        camera.height,
        stride,
        camera.bayer,
        camera.black,
        camera.clip,
        camera.rotation,
        pipeline,
        mode_name,
        base,
        exposure.lines,
        exposure.gain,
        exposure.digital,
        exposure.lines as f32 * camera.line_us,
        rendering.wb[0],
        rendering.wb[1],
        rendering.wb[2],
        rendering.light,
        rendering.ct,
        rendering.ccm.map(|value| value.to_string()).join(" "),
    );
    for group in groups {
        if !group.frames.is_empty() {
            text.push_str(&format!(
                "group {} {}\n",
                group.exposure,
                group.frames.len()
            ));
        }
    }
    notes.write_all(text.as_bytes())
}

#[cfg(test)]
mod burst_tests {
    use super::*;
    use crate::camera::{Bayer, Camera, Colour, Facing, Pipeline};
    use crate::profile::GainModel;

    fn ovx9500_like() -> Camera {
        Camera {
            id: "ovx9500".into(),
            model: "ovx9500".into(),
            name: "OVX9500".into(),
            entity: "ovx9500 8-0010".into(),
            media: std::path::PathBuf::new(),
            phy: "msm_csiphy3".into(),
            pipeline: Pipeline::QcomCamss,
            facing: Facing::Back,
            role: Some(crate::camera::Role::Main),
            zoom: None,
            width: 4096,
            height: 3072,
            bayer: Bayer::Bggr,
            black: 64.0,
            clip: 1000.0,
            line_us: 10.0,
            min_lines: 4,
            max_lines: 3317,
            line_step: 1,
            gain: Some(GainModel {
                m0: 1.0,
                c0: 0.0,
                m1: 0.0,
                c1: 256.0,
            }),
            gain_codes: 256..=4080,
            max_gain: 15.9375,
            rotation: 90,
            mirror: false,
            lens: None,
            ois: None,
            colour: Colour::untuned(),
            tuned: false,
            notes: Vec::new(),
        }
    }

    #[test]
    fn adaptive_burst_uses_vblank_and_skips_short_brackets_in_dim_flat_scene() {
        let cam = ovx9500_like();
        // Dim indoor preview capped at 33 ms, 15.9x analog, 6x digital, no highlights.
        let preview = Exposure::of(33_170.0 * 15.9375 * 6.0, &cam);
        assert!(preview.digital > 5.5);

        // With 200 ms VBLANK available and low highlights (0.25), Night mode
        // absorbs digital gain into real shutter time and skips 0.25x frames.
        let (plan, base_exp) = burst_plan(preview, CaptureMode::Night, 0.25, 20_000, &cam);
        assert_eq!(plan.len(), 1);
        assert!(base_exp.lines >= 19_000);
        assert!(base_exp.digital <= 1.05);
        assert!((6..=12).contains(&plan[0].1));

        // With strong backlit highlights (0.96), HDR shoots 3 brackets.
        let bright = Exposure::of(33_170.0, &cam);
        let (hdr_plan, _) = burst_plan(bright, CaptureMode::Hdr, 0.96, 12_500, &cam);
        assert_eq!(hdr_plan.len(), 3);
        assert!(hdr_plan[1].0.on_sensor(&cam) < hdr_plan[0].0.on_sensor(&cam));
        assert!(hdr_plan[2].0.on_sensor(&cam) < hdr_plan[1].0.on_sensor(&cam));
    }
}
