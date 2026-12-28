//! One client's session, on a thread of its own: the camera it has open,
//! the preview rendered from every frame, auto exposure, white balance and
//! the focus sweep on it, and the bursts its photos are developed from.
//!
//! One camera streams at a time. The session that opens one last takes it:
//! the one streaming hears `Failed(0, ..)` and closes.

use std::fs::File;
use std::io::Write;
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

/// Temporal denoise for the preview: pixels that barely changed since the
/// previous frame are averaged with it (a quarter blend), moving ones pass
/// through untouched so there is no trail.
fn temporal_blend(prev: &mut [u8], cur: &[u8]) {
    for (p, c) in prev.chunks_exact_mut(4).zip(cur.chunks_exact(4)) {
        let d = (c[0] as i32 - p[0] as i32)
            .abs()
            .max((c[1] as i32 - p[1] as i32).abs())
            .max((c[2] as i32 - p[2] as i32).abs());
        let w = if d <= 18 {
            64u32
        } else if d >= 48 {
            256u32
        } else {
            64 + (d as u32 - 18) * 192 / 30
        };
        for i in 0..3 {
            p[i] = ((p[i] as u32 * (256 - w) + c[i] as u32 * w + 128) >> 8) as u8;
        }
        p[3] = c[3];
    }
}
/// The focus sweep's precision: it stops once the search bracket is no
/// wider than this fraction of the lens travel. The steps are for a travel
/// of `TRAVEL` positions and scale with the lens's.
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

/// A focus sweep: a golden-section search over the lens travel. It probes
/// two points, then keeps the bracket that holds the sharpest one and
/// shrinks it by the golden ratio, so it converges in about ten lens moves
/// instead of walking the whole travel.
struct Sweep {
    x: f32,
    y: f32,
    /// Frames to skip before the next measurement.
    wait: usize,
    /// The lens position to measure next, and which probe it is.
    measuring: Option<(u8, u32)>,
    /// How many of the initial two probes have been measured.
    stage: u8,
    a: u32,
    b: u32,
    p1: u32,
    p2: u32,
    f1: f32,
    f2: f32,
    tolerance: u32,
    scores: Vec<(u32, f32)>,
    /// The position and sharpness the sweep settled on, once finished.
    best: Option<(u32, f32)>,
}

impl Sweep {
    fn new(x: f32, y: f32, lens: &Lens) -> Self {
        let a = *lens.travel.start();
        let b = *lens.travel.end();
        let span = b.saturating_sub(a).max(1);
        let tolerance = (FINE * span / TRAVEL).max(1);
        let lower = 0.381_966_011_250_105_1_f64;
        let p1 = (a as f64 + lower * span as f64).round() as u32;
        let p2 = (b as f64 - lower * span as f64).round() as u32;
        let (p1, p2) = if p1 < p2 { (p1, p2) } else { (a, b) };
        Self {
            x,
            y,
            wait: 0,
            measuring: None,
            stage: 0,
            a,
            b,
            p1,
            p2,
            f1: f32::MIN,
            f2: f32::MIN,
            tolerance,
            scores: Vec::new(),
            best: None,
        }
    }
}

/// Keeps reflecting focus after a sweep: the sharpness at the settled
/// focus is remembered, and when it falls well below that for several
/// frames in a row the session sweeps again on its own.
struct Tracking {
    x: f32,
    y: f32,
    score: f32,
    calm: u32,
    low: u32,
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
        let camera = find(id).ok_or_else(|| format!("no camera {id}"))?;
        let failed = |error: std::io::Error| format!("{}: {error}", camera.name);
        let gpu = gpu();
        let gpu_dmabuf = gpu.as_ref().is_some_and(|gpu| gpu.supports_dmabuf());
        // The sensor occasionally misses its first stream-on after standby:
        // STREAMON succeeds but the first frame never arrives. Open and ready
        // the pipeline a few times before reporting the failure to the client.
        const OPEN_TRIES: u32 = 5;
        let mut device = {
            let mut tries = 0u32;
            loop {
                tries += 1;
                let wait_ms = if tries == 1 { 300 } else { 900 };
                let opened = Device::open(camera.clone(), gpu_dmabuf).and_then(|mut device| {
                    let ready = device.ready(wait_ms).map(|_| ());
                    match ready {
                        Ok(()) => Ok(device),
                        Err(error) => Err(error),
                    }
                });
                match opened {
                    Ok(device) => break device,
                    Err(error) if tries < OPEN_TRIES => {
                        eprintln!("braun: {}: retrying after {error}", camera.id);
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                    Err(error) => return Err(failed(error)),
                }
            }
        };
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
        let mut exposure = Exposure::of(20_000.0, &camera);
        device
            .expose(exposure.lines, exposure.gain)
            .map_err(failed)?;
        let mut rendering = Rendering::neutral(&camera.colour);
        let mut tracking: Option<Tracking> = None;
        let mut sweep = camera
            .lens
            .as_ref()
            .map(|lens| Sweep::new(0.5, 0.5, lens));
        let mut focus = camera.lens.as_ref().map_or(0, |lens| lens.start);
        device.focus(focus).map_err(failed)?;

        let slot_bytes = isp::largest_preview(&camera);
        let mut shared = Shared::create(SLOTS * slot_bytes).map_err(failed)?;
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
        let mut denoise: Option<(usize, usize, usize, Vec<u8>)> = None;
        loop {
            if WANTED.load(Ordering::SeqCst) != self.id {
                tell(
                    &self.socket,
                    &Reply::Failed(0, "another app took the camera".into()),
                );
                return Ok(Stop::Close);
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
                    Request::Zoom(zoom) => {
                        self.zoom = zoom;
                        tracking = None;
                    }
                    Request::Focus(x, y) => {
                        if let Some(lens) = &camera.lens {
                            sweep = Some(Sweep::new(x, y, lens));
                            tracking = None;
                        }
                    }
                    Request::Release(slot) => {
                        if let Some(held) = held.get_mut(slot as usize) {
                            *held = false;
                        }
                    }
                    Request::Shoot(shot, size) => {
                        self.shoot(shot, size, fds, &mut device, exposure, &rendering)
                            .map_err(failed)?;
                        // Back to the preview's exposure.
                        device
                            .expose(exposure.lines, exposure.gain)
                            .map_err(failed)?;
                        since_exposure = 0;
                        if let Some(t) = &mut tracking {
                            t.calm = 15;
                            t.low = 0;
                        }
                    }
                }
            }

            let frame = device.latest_frame().map_err(failed)?;
            let frame_index = frame.index;
            let mut cpu_preview = None;
            let (bgra, pw, ph, stats) = if let Some(gs) = &mut gpu_session {
                match gs.preview(
                    frame_index,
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
            let finished = if let Some(active) = &mut sweep {
                step_sweep(active, bgra, pw, ph, &device, &mut focus)
                    .map_err(failed)?
                    .then_some((active.x, active.y, active.best))
            } else {
                None
            };
            if let Some((x, y, best)) = finished {
                tracking = best.map(|(_, score)| Tracking {
                    x,
                    y,
                    score,
                    calm: 15,
                    low: 0,
                });
                sweep = None;
            }
            if sweep.is_none()
                && let Some(t) = &mut tracking
            {
                if t.calm > 0 {
                    t.calm -= 1;
                } else if let Some(lens) = &camera.lens {
                    let now = isp::sharpness_slice(bgra, pw, ph, t.x, t.y);
                    if now < t.score * 0.55 {
                        t.low += 1;
                        if t.low >= 5 {
                            eprintln!(
                                "braun: {}: refocusing: sharpness {:.0} is below {:.0}",
                                camera.id, now, t.score
                            );
                            sweep = Some(Sweep::new(t.x, t.y, lens));
                            tracking = None;
                        }
                    } else {
                        t.low = 0;
                    }
                }
            }
            let reuse = matches!(&denoise, Some((w, h, idx, buf))
                if *w == pw && *h == ph && *idx != frame_index && buf.len() == bgra.len());
            if reuse {
                let (_, _, idx, buf) = denoise.as_mut().unwrap();
                temporal_blend(buf, bgra);
                *idx = frame_index;
            } else {
                denoise = Some((pw, ph, frame_index, bgra.to_vec()));
            }
            let bgra: &[u8] = denoise.as_ref().unwrap().3.as_slice();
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
fn golden_probe(a: u32, b: u32, upper: bool) -> u32 {
    const LOWER: f64 = 0.381_966_011_250_105_1;
    let span = b.saturating_sub(a) as f64;
    if upper {
        (a as f64 + (1.0 - LOWER) * span).round() as u32
    } else {
        (a as f64 + LOWER * span).round() as u32
    }
}

fn sweep_finish(
    sweep: &mut Sweep,
    device: &Device,
    focus: &mut u32,
) -> std::io::Result<bool> {
    let (best, score) = sweep
        .scores
        .iter()
        .cloned()
        .fold((sweep.p1, f32::MIN), |a, b| if b.1 > a.1 { b } else { a });
    eprintln!(
        "braun: sweep done best={best} score={score:.4} evals={}",
        sweep.scores.len()
    );
    sweep.best = Some((best, score));
    *focus = best;
    device.focus(best)?;
    Ok(true)
}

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
    if let Some((role, at)) = sweep.measuring.take() {
        let score = isp::sharpness_slice(bgra, width, height, sweep.x, sweep.y);
        sweep.scores.push((at, score));
        if role == 1 {
            sweep.p1 = at;
            sweep.f1 = score;
        } else {
            sweep.p2 = at;
            sweep.f2 = score;
        }
        if sweep.stage < 2 {
            sweep.stage += 1;
            if sweep.stage == 1 {
                let at = sweep.p2;
                device.focus(at)?;
                sweep.measuring = Some((2, at));
                sweep.wait = 1;
                return Ok(false);
            }
        }
        loop {
            if sweep.b.saturating_sub(sweep.a) <= sweep.tolerance {
                return sweep_finish(sweep, device, focus);
            }
            if sweep.f1 < sweep.f2 {
                sweep.a = sweep.p1;
                sweep.p1 = sweep.p2;
                sweep.f1 = sweep.f2;
                let at = golden_probe(sweep.a, sweep.b, true);
                if at <= sweep.p1 || at >= sweep.b {
                    return sweep_finish(sweep, device, focus);
                }
                sweep.p2 = at;
                device.focus(at)?;
                sweep.measuring = Some((2, at));
                sweep.wait = 1;
                return Ok(false);
            } else {
                sweep.b = sweep.p2;
                sweep.p2 = sweep.p1;
                sweep.f2 = sweep.f1;
                let at = golden_probe(sweep.a, sweep.b, false);
                if at >= sweep.p2 || at <= sweep.a {
                    return sweep_finish(sweep, device, focus);
                }
                sweep.p1 = at;
                device.focus(at)?;
                sweep.measuring = Some((1, at));
                sweep.wait = 1;
                return Ok(false);
            }
        }
    }
    // Start: move to the lower probe.
    let at = sweep.p1;
    device.focus(at)?;
    sweep.measuring = Some((1, at));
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
