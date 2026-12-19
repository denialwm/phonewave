//! One client's session, on a thread of its own: the camera it has open,
//! the preview rendered from every frame, auto exposure, white balance and
//! the focus sweep on it, and the bursts its photos are developed from.
//!
//! One camera streams at a time. The session that opens one last takes it:
//! the one streaming hears `Failed(0, ..)` and closes.

#[path = "recovery.rs"]
mod recovery;

/// Select CPU-only previews before opening a camera.
pub fn cpu_only() {
    let _ = GPU.set(None);
}

#[path = "af.rs"]
mod af;
use std::fs::File;
use std::io::Write;
use std::ops::RangeInclusive;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::camera::{self, Camera, Lens};
use crate::device::Device;
use crate::gpu::Gpu;
use crate::isp::{self, Exposure, Rendering, Tone};
use crate::photo::{self, Group};
use crate::proto::{self, Reply, Request, Shared};

/// Frames the sensor takes to apply new exposure controls, plus one.
const SETTLE: usize = 3;
/// Auto exposure looks again after this many frames, once the last change
/// has landed.
const AE_EVERY: usize = 3;
/// The burst, relative to the exposure auto exposure chose: a group longer
/// for the shadows, a shorter one, and a much shorter one for the lights.
const BRACKET: [(f32, usize); 3] = [(2.0, 8), (0.25, 4), (1.0 / 16.0, 4)];
/// The focus sweep: coarse over the whole travel, then fine around the
/// best coarse position. The steps are for a travel of `TRAVEL` positions
/// and scale with the lens's.
const COARSE: u32 = 80;
const FINE: u32 = 16;
const TRAVEL: u32 = 1023;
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

// A seed only orders fresh measurements. It never substitutes for an
// in-focus result. Keep just one recent IMX650 code, never an image or ROI.
#[derive(Clone, Copy)]
struct TeleSeed {
    code: u32,
    when: std::time::Instant,
    wall: std::time::SystemTime,
}
impl TeleSeed {
    fn recent(self, travel: &RangeInclusive<u32>) -> Option<u32> {
        let limit = std::time::Duration::from_secs(45);
        (travel.contains(&self.code)
            && self.when.elapsed() < limit
            && self.wall.elapsed().is_ok_and(|age| age < limit))
        .then_some(self.code)
    }
}
static TELE_SEED: Mutex<Option<TeleSeed>> = Mutex::new(None);

#[test]
fn last_lens_position_must_be_recent_and_in_range() {
    use std::time::{Duration, Instant, SystemTime};
    let t = TeleSeed {
        code: 16,
        when: Instant::now(),
        wall: SystemTime::now(),
    };
    let old = Duration::from_secs(46);
    assert_eq!(t.recent(&(15..=767)), Some(16));
    assert_eq!(t.recent(&(32..=767)), None);
    assert_eq!(
        TeleSeed {
            wall: t.wall - old,
            ..t
        }
        .recent(&(15..=767)),
        None
    );
    assert_eq!(
        TeleSeed {
            wall: t.wall + old,
            ..t
        }
        .recent(&(15..=767)),
        None
    );
    assert_eq!(
        TeleSeed {
            when: t.when - old,
            ..t
        }
        .recent(&(15..=767)),
        None
    );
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
            "braun: {} ({}, {}): {}x{} {:?}, {:.3} us lines, {}..{} lines, gain to {}x{}{}",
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
    };
    std::thread::Builder::new()
        .name(format!("session {}", session.id))
        .spawn(move || session.run())
        .map(drop)
}

struct Sweep {
    x: f32,
    y: f32,
    positions: Vec<u32>,
    next: usize,
    /// Frames to skip before the next measurement.
    wait: usize,
    scores: Vec<(u32, f32)>,
    fine: bool,
    travel: RangeInclusive<u32>,
    coarse_step: u32,
    fine_step: u32,
}

impl Sweep {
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
        let mut selected = id.to_owned();
        let mut base = if camera::xperia() { base_for(id) } else { None };
        let id = if base.is_some() { "imx650" } else { id };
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
        if camera::xperia() && id == "imx650" {
            device.stream_on().map_err(failed)?;
        }
        let mut exposure = Exposure::of(20_000.0, &camera);
        device
            .expose(exposure.lines, exposure.gain)
            .map_err(failed)?;
        let mut rendering = Rendering::neutral(&camera.colour);
        let mut sweep = camera
            .lens
            .as_ref()
            .map(|lens| Sweep::coarse(0.5, 0.5, lens));
        let near = if camera::xperia() && camera.id == "imx650" {
            15
        } else {
            0
        };
        let focus_window =
            |travel: std::ops::RangeInclusive<u32>| (*travel.start()).max(near)..=*travel.end();
        let mut native = None;
        if let Some(n) = base {
            let (goal, crop) = optical(n, self.zoom);
            self.zoom = crop;
            device.focal_length(goal).map_err(failed)?;
            native = Some(goal);
        }
        let mut focus = camera.lens.as_ref().map_or(0, |lens| lens.start);
        device.focus(focus).map_err(failed)?;

        let pdx = camera::xperia()
            && matches!(camera.id.as_str(), "imx888" | "imx563" | "imx650")
            && camera.lens.is_some();
        let mut scan = None;
        let mut locked = focus;
        // Only this stream's fully checked focus can seed the edge probe.
        let mut live_edge = false;
        let mut center_since: Option<std::time::Instant> = None;
        // Only this stream can reuse a recent dark, centered sweep.
        let mut flat_since: Option<std::time::Instant> = None;
        if pdx && let Some(lens) = &camera.lens {
            if native.is_some() {
                let seed = TELE_SEED.lock().unwrap_or_else(|p| p.into_inner()).take();
                if let Some(code) = seed.and_then(|s| s.recent(&focus_window(lens.travel.clone())))
                {
                    locked = code;
                }
            }
            let initial = af::Scan::new((0.5, 0.5), focus_window(lens.travel.clone()), locked);
            scan = Some(if native.is_some() {
                initial.parked()
            } else {
                initial
            });
            sweep = None;
        }
        let mut pending = None;
        let slot_bytes = isp::largest_preview(&camera);
        let mut shared = Shared::create(SLOTS * slot_bytes).map_err(failed)?;
        let mut strip = Vec::new();
        let mut held = [false; SLOTS];
        let (width, height) = camera.upright();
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
        let tone = Tone::new();
        let mut since_exposure = 0;
        let mut sequence = 0u64;
        let mut recovery = recovery::Recovery::default();
        // STREAMOFF releases the CCI reference. Keep desired focal length
        // in memory while stopped and coalesce motion before issuing it.
        let mut restart = false;
        let mut applied = native;
        let mut point = (0.5, 0.5);
        loop {
            if WANTED.load(Ordering::SeqCst) != self.id {
                tell(
                    &self.socket,
                    &Reply::Failed(0, "another app took the camera".into()),
                );
                return Ok(Stop::Close);
            }
            loop {
                let ready = if scan.is_none() && !restart {
                    pending.take()
                } else {
                    None
                };
                let (request, fds) = match ready.map_or_else(|| self.next(false), |v| Ok(Some(v))) {
                    Ok(Some(next)) => next,
                    Ok(None) => break,
                    Err(()) => return Ok(Stop::Gone),
                };
                match request {
                    Request::Open(next) if next == selected => {}
                    Request::Open(next)
                        if base.is_some() && base_for(&next).is_some() && pending.is_none() =>
                    {
                        selected = next;
                        base = base_for(&selected);
                        self.zoom = 1.;
                        let goal = base.ok_or("unknown optical preset")?;
                        point = (0.5, 0.5);
                        native = Some(goal);

                        let lens = camera.lens.as_ref().ok_or("missing zoom actuator")?;
                        scan = Some(
                            af::Scan::new((0.5, 0.5), lens.travel.clone(), locked).follow_center(
                                live_edge,
                                goal,
                                flat_since,
                                self.zoom,
                                center_since,
                            ),
                        );
                        if proto::send(self.socket.as_fd(), &opened.encode(), &[shared.fd()])
                            .is_err()
                        {
                            return Ok(Stop::Gone);
                        }
                    }
                    Request::Open(next) => return Ok(Stop::Open(next)),
                    Request::Close => return Ok(Stop::Close),
                    Request::Zoom(zoom) => {
                        if !zoom.is_finite() || zoom < 1. || pending.is_some() {
                            continue;
                        }
                        if let Some(n) = base {
                            let (goal, crop) = optical(n, zoom);
                            if native != Some(goal) {
                                point = (0.5, 0.5);
                                native = Some(goal);

                                let lens = camera.lens.as_ref().ok_or("missing zoom actuator")?;
                                scan = Some(
                                    af::Scan::new((0.5, 0.5), lens.travel.clone(), locked)
                                        .follow_center(
                                            live_edge,
                                            goal,
                                            flat_since,
                                            crop,
                                            center_since,
                                        ),
                                );
                            }
                            if crop != 1. {
                                center_since = None;
                            }
                            if self.zoom != crop
                                && let Some(active) = &mut scan
                            {
                                active.cancel_local();
                            }
                            self.zoom = crop;
                        } else {
                            self.zoom = zoom;
                        }
                    }
                    Request::Focus(x, y) => {
                        if let Some(lens) = &camera.lens {
                            if pdx {
                                if pending.is_none() && x.is_finite() && y.is_finite() {
                                    if selected == "imx650-mid"
                                        && let Some(last) = native
                                        && let Some(goal) = select_mark(x, y, last)
                                    {
                                        if goal != last {
                                            point = (0.5, 0.5);
                                            native = Some(goal);
                                            self.zoom = 1.;

                                            scan = Some(
                                                af::Scan::new(
                                                    (0.5, 0.5),
                                                    lens.travel.clone(),
                                                    locked,
                                                )
                                                .follow_center(
                                                    live_edge,
                                                    goal,
                                                    None,
                                                    1.,
                                                    center_since,
                                                ),
                                            );
                                        }
                                    } else {
                                        center_since = None;
                                        flat_since = None;
                                        point = (x, y);
                                        if native.is_some()
                                            && scan
                                                .as_mut()
                                                .is_some_and(|s| s.retarget_unmeasured(point))
                                        {
                                        } else {
                                            let next =
                                                af::Scan::new(point, lens.travel.clone(), locked);
                                            scan = Some(
                                                if native.is_some()
                                                    && scan.is_none()
                                                    && focus == locked
                                                {
                                                    next.tapped()
                                                } else {
                                                    next
                                                },
                                            );
                                        }
                                    }
                                }
                            } else {
                                sweep = Some(Sweep::coarse(x, y, lens));
                            }
                        }
                    }
                    Request::Release(slot) => {
                        if let Some(held) = held.get_mut(slot as usize) {
                            *held = false;
                        }
                    }
                    Request::Shoot(shot, size) => {
                        if restart {
                            tell(
                                &self.socket,
                                &Reply::Failed(shot, "Preview interrupted. Try again.".into()),
                            );
                            continue;
                        }
                        if scan.is_some() {
                            if pending.is_none() {
                                pending = Some((Request::Shoot(shot, size), fds));
                            } else {
                                tell(
                                    &self.socket,
                                    &Reply::Failed(shot, "Capture already pending.".into()),
                                );
                            }
                            continue;
                        }
                        self.shoot(shot, size, fds, &mut device, exposure, &rendering)
                            .map_err(failed)?;
                        // Back to the preview's exposure.
                        device
                            .expose(exposure.lines, exposure.gain)
                            .map_err(failed)?;
                        since_exposure = 0;
                    }
                }
            }

            // Always drain Close, disconnect and session changes before
            // restarting. Never fabricate a frame or repeat a shutter request.
            if restart {
                if WANTED.load(Ordering::SeqCst) != self.id {
                    continue;
                }
                center_since = None;
                live_edge = false;
                flat_since = None;
                device
                    .restart_preview()
                    .map_err(|e| format!("{}: restart preview: {e}", camera.name))?;
                if let Some(goal) = native {
                    device
                        .focal_length(goal)
                        .map_err(|e| format!("{}: restore optical: {e}", camera.name))?;
                    applied = native;
                    let lens = camera.lens.as_ref().ok_or("missing zoom actuator")?;
                    scan = Some(af::Scan::new(point, lens.travel.clone(), locked).parked());
                }
                if pdx {
                    device.focus(focus).map_err(failed)?;
                }
                device
                    .expose(exposure.lines, exposure.gain)
                    .map_err(failed)?;
                since_exposure = 0;
                restart = false;
            } else if let Some(goal) = native
                && applied != native
            {
                device.focal_length(goal).map_err(failed)?;
                applied = native;
            }
            let settled = scan.is_none() || device.focus_ready().map_err(failed)?;
            let frame = match device.latest_frame() {
                Ok(frame) => frame,
                Err(error)
                    if camera::xperia()
                        && recovery.allow(id, error.kind(), std::time::Instant::now()) =>
                {
                    eprintln!("braun: {id} timeout after {sequence} previews");
                    if let Some((Request::Shoot(shot, _), _)) = pending.take() {
                        tell(
                            &self.socket,
                            &Reply::Failed(shot, "Preview interrupted. Try again.".into()),
                        );
                    }
                    device.pause_preview().map_err(failed)?;
                    // CCI autosuspend is 1 s. Give it one complete idle period,
                    // then process pending close and ownership changes first.
                    std::thread::sleep(std::time::Duration::from_millis(1250));
                    restart = true;
                    continue;
                }
                Err(error) => return Err(failed(error)),
            };
            if recovery.delivered() {
                eprintln!("braun: {id} recovered after {sequence} previews");
            }
            if let Some(active) = &mut scan {
                if native.is_some() {
                    if settled {
                        active.capture(&camera, &frame, self.zoom);
                    }
                    // This frame has already finished writing. Start the
                    // next leg while rendering it. The driver serializes motion.
                    if let Some(pos) = active.command() {
                        frame.focus(pos).map_err(failed)?;
                        focus = pos;
                    }
                } else if settled {
                    active.frame(&camera, frame.data, frame.stride, self.zoom);
                }
            }
            let mut cpu_preview = None;
            let (bgra, pw, ph, stats) = if let Some(gs) = &mut gpu_session {
                match gs.preview(
                    frame.index,
                    frame.data,
                    &camera,
                    &rendering,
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
                            &camera,
                            &rendering,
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
                    &camera,
                    &rendering,
                    exposure.digital,
                    self.zoom,
                    &tone,
                );
                let (w, h) = (preview.width, preview.height);
                let preview = cpu_preview.insert(preview);
                (preview.bgra.as_slice(), w, h, stats)
            };
            since_exposure += 1;
            if since_exposure >= AE_EVERY
                && let Some(next) = isp::meter(&stats, exposure, &camera)
            {
                exposure = next;
                device
                    .expose(exposure.lines, exposure.gain)
                    .map_err(failed)?;
                since_exposure = 0;
            }
            isp::balance(&stats, &mut rendering, &camera.colour, exposure.digital);
            if let Some(active) = &mut sweep
                && step_sweep(active, bgra, pw, ph, &device, &mut focus).map_err(failed)?
            {
                sweep = None;
            }
            if let Some(active) = &mut scan {
                if native.is_none()
                    && let Some(pos) = active.command()
                {
                    device.focus(pos).map_err(failed)?;
                    focus = pos;
                }
                if active.done() {
                    if native.is_some() {
                        let mut seed = TELE_SEED.lock().unwrap_or_else(|p| p.into_inner());
                        live_edge = active.confirmed(focus);
                        center_since = (active.center_seed(focus) && self.zoom == 1.)
                            .then(std::time::Instant::now);
                        flat_since =
                            (active.flat_center() && self.zoom == 1.).then(std::time::Instant::now);
                        *seed = live_edge.then(|| TeleSeed {
                            code: focus,
                            when: std::time::Instant::now(),
                            wall: std::time::SystemTime::now(),
                        });
                    }
                    locked = focus;
                    scan = None;
                }
            }
            // A client still reading every slot misses this frame.
            if let Some(slot) = held.iter().position(|held| !held)
                && shared.write(slot * slot_bytes, bgra)
                && (selected != "imx650-mid"
                    || ruler(
                        &mut shared,
                        slot * slot_bytes,
                        bgra,
                        (pw, ph),
                        native.unwrap_or(1230),
                        scan.is_some(),
                        &mut strip,
                    ))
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
        }
    }

    /// Takes photo `shot`: keeps the raw frame if asked, takes the burst,
    /// and develops it on a thread of its own into the client's file.
    fn shoot(
        &self,
        shot: u32,
        size: Option<(u32, u32)>,
        fds: Vec<OwnedFd>,
        device: &mut Device,
        exposure: Exposure,
        rendering: &Rendering,
    ) -> std::io::Result<()> {
        let mut files = fds.into_iter().map(File::from);
        let Some(jpeg) = files.next() else {
            tell(
                &self.socket,
                &Reply::Failed(shot, "no file for the photo".into()),
            );
            return Ok(());
        };
        if let (Some(raw), Some(notes)) = (files.next(), files.next()) {
            keep_raw(device, raw, notes, exposure, rendering)?;
        }
        let groups = burst(device, exposure)?;
        tell(&self.socket, &Reply::Captured(shot));
        let camera = device.camera.clone();
        let stride = device.stride();
        let socket = self.socket.clone();
        let rendering = *rendering;
        let base = exposure.on_sensor(&camera);
        let zoom = self.zoom;
        std::thread::spawn(move || {
            let reply = match photo::develop(
                &groups,
                &camera,
                stride,
                base,
                exposure.digital,
                zoom,
                size,
                &rendering,
                jpeg,
            ) {
                Ok(()) => Reply::Saved(shot),
                Err(error) => Reply::Failed(shot, format!("developing the photo: {error}")),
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
    sweep.next += 1;
    // The frame being exposed while the lens moves is soft; measure the next.
    sweep.wait = 1;
    Ok(false)
}

/// Takes the bracketed burst around `exposure`.
fn burst(device: &mut Device, exposure: Exposure) -> std::io::Result<Vec<Group>> {
    let camera = device.camera.clone();
    let mut groups = Vec::new();
    for (factor, count) in BRACKET {
        let group_exposure = Exposure::of(exposure.on_sensor(&camera) * factor, &camera);
        device.expose(group_exposure.lines, group_exposure.gain)?;
        for _ in 0..SETTLE {
            device.frame()?;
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
    Ok(groups)
}

/// Writes the raw frame the preview shows to `raw` (packed RAW10 as the
/// sensor sends it) and how it was exposed and rendered to `notes`.
fn keep_raw(
    device: &mut Device,
    mut raw: File,
    mut notes: File,
    exposure: Exposure,
    rendering: &Rendering,
) -> std::io::Result<()> {
    let camera = device.camera.clone();
    let stride = device.stride();
    let frame = device.frame()?;
    raw.write_all(frame.data)?;
    let text = format!(
        "sensor {}\nwidth {}\nheight {}\nstride {}\nbayer {:?}\nblack {}\nlines {}\ngain {}\ndigital {}\nexposure_us {}\nwb {} {} {}\nlight {}\nct {}\nccm {}\n",
        camera.name,
        camera.width,
        camera.height,
        stride,
        camera.bayer,
        camera.black,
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
    notes.write_all(text.as_bytes())
}

// Sony's optical scale is relative to 1022. Keep the service protocol
// relative to the selected lens button. Never crop inside the optical span.
pub(crate) const PRESETS: [(&str, i32, f64); 3] = [
    ("imx650", 1022, 3.54),
    ("imx650-mid", 1230, 4.25),
    ("imx650-long", 1450, 5.21),
];
fn base_for(id: &str) -> Option<i32> {
    PRESETS.iter().find(|v| v.0 == id).map(|v| v.1)
}

fn optical(base: i32, input: f32) -> (i32, f32) {
    let ratio = if input.is_finite() {
        input.clamp(1., 16.)
    } else {
        1.
    };
    let request = ratio * base as f32;
    let code = (request.round() as i32).clamp(1022, 1450);
    (code, (request / 1450.).max(1.))
}
#[test]
fn optical_before_crop() {
    for n in 1022..=1450 {
        assert_eq!(optical(1022, n as f32 / 1022.), (n, 1.));
    }
    for (id, n, _) in PRESETS {
        assert_eq!(base_for(id), Some(n));
        assert_eq!(optical(n, 1.), (n, 1.));
    }
    assert_eq!(base_for("imx563"), None);
    assert_eq!(optical(1022, f32::NAN), (1022, 1.));
    assert_eq!(optical(1450, 2.), (1450, 2.));
}

// Only the logical variable lens exposes this UI. The camera client reports
// taps in normalized, upright preview coordinates. Never touch the raw frame.
const LEFT: f32 = 0.16;
const RIGHT: f32 = 0.84;
const HEIGHT: f32 = 0.085;
fn select_mark(x: f32, y: f32, last: i32) -> Option<i32> {
    if !(0.03..=0.97).contains(&x) || (y - HEIGHT).abs() > 0.039 || !y.is_finite() {
        return None;
    }
    Some(
        if x < 0.13 {
            last - 1
        } else if x > 0.87 {
            last + 1
        } else {
            1022 + ((x - LEFT) * 428. / (RIGHT - LEFT)).round() as i32
        }
        .clamp(1022, 1450),
    )
}

// Composite just the affected rows into the outgoing preview slot. The
// amber needle is a requested focal position; white indicates AF finished.
fn ruler(
    shared: &mut Shared,
    offset: usize,
    bgra: &[u8],
    (w, h): (usize, usize),
    target: i32,
    busy: bool,
    scratch: &mut Vec<u8>,
) -> bool {
    if w < 100 || h < 150 || bgra.len() != w * h * 4 {
        return false;
    }
    let cy = (HEIGHT * h as f32).round() as i32;
    let radius = (w as i32 / 20).min((h as i32 * 39) / 1000).max(3);
    let top = (cy - radius) as usize;
    let start = 4 * top * w;
    scratch.clear();
    scratch.extend_from_slice(&bgra[start..start + 4 * w * (2 * radius + 1) as usize]);
    let px = |t: f32| (t * w as f32).round() as i32;
    let (a, b) = (px(LEFT), px(RIGHT));
    let thumb = a + ((target - 1022) * (b - a) + 214) / 428;
    let r = (radius * 3 / 5).max(2);
    let thick = (w as i32 / 400).max(1);
    let white = [247, 247, 247, 255];
    let accent = if busy { [70, 190, 255, 255] } else { white };
    for y in -radius..=radius {
        for x in px(0.03)..px(0.97) {
            let cap = (px(0.08) - x).max(x - px(0.92)).max(0);
            if cap * cap + y * y > radius * radius {
                continue;
            }
            let i = ((y + radius) as usize * w + x as usize) * 4;
            let dot = (x - thumb) * (x - thumb) + y * y;
            let plus = x - px(0.92);
            let minus = x - px(0.08);
            let ink = if dot <= r * r {
                Some(if dot < r * r / 5 {
                    [22, 22, 22, 255]
                } else {
                    accent
                })
            } else if (a..=b).contains(&x) && y.abs() <= thick {
                Some(if x < thumb {
                    accent
                } else {
                    [140, 140, 140, 255]
                })
            } else if ((minus.abs().min(plus.abs()) <= radius / 2 && y.abs() <= thick)
                || (plus.abs() <= thick && y.abs() <= radius / 2))
                || ((a..=b).contains(&x)
                    && y.abs() <= radius / 4
                    && ((x - a) * 8 + (b - a) / 2)
                        .rem_euclid(b - a)
                        .abs_diff((b - a) / 2)
                        <= 8 * thick as u32)
            {
                Some(white)
            } else {
                None
            };
            if let Some(c) = ink {
                scratch[i..i + 4].copy_from_slice(&c);
            } else {
                for ch in &mut scratch[i..i + 3] {
                    *ch /= 4;
                }
            }
        }
    }
    shared.write(offset + start, scratch)
}

#[test]
fn optical_tap_strip() {
    for i in 0..=428 {
        assert_eq!(
            select_mark(LEFT + (RIGHT - LEFT) * i as f32 / 428., HEIGHT, 1230),
            Some(1022 + i)
        );
    }
    assert_eq!(select_mark(0.92, HEIGHT, 1450), Some(1450));
    assert_eq!(select_mark(0.08, HEIGHT, 1230), Some(1229));
    assert_eq!(select_mark(0.5, 0.5, 1230), None);
    assert_eq!(select_mark(f32::NAN, HEIGHT, 1230), None);
    for (w, h) in [(101, 151), (756, 1012), (3024, 4048)] {
        let raw = vec![160; w * h * 4];
        let mut out = Shared::create(raw.len()).unwrap();
        assert!(ruler(&mut out, 0, &raw, (w, h), 1230, true, &mut vec![]));
        assert!(raw.iter().all(|p| *p == 160));
    }
}
