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

use crate::camera::{self, Camera, Facing, Lens};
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
/// Frames the sweep waits for auto exposure to settle before it measures
/// anyway: frames on their way to a new exposure measure noise, not focus.
const SWEEP_HOLD: usize = 30;
/// Allow the initial frame, both passes and the final move on a lens
/// that skips two frames per step, even after the full exposure hold.
pub const FOCUS_PREVIEW_FRAMES: usize = SWEEP_HOLD + 1 + 60;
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
    };
    std::thread::Builder::new()
        .name(format!("session {}", session.id))
        .spawn(move || session.run())
        .map(drop)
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
        settle_frames: 1,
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
    coarse_peak: Option<u32>,
    travel: RangeInclusive<u32>,
    coarse_step: u32,
    fine_step: u32,
    skip_frames: usize,
}

impl Sweep {
    /// Keep a tap on the same part of the sensor during a turn.
    fn turn(&mut self, from: u32, to: u32, mirror: bool) {
        let turn = if mirror {
            from + 360 - to
        } else {
            to + 360 - from
        } % 360;
        for _ in 0..turn / 90 {
            (self.x, self.y) = (1.0 - self.y, self.x);
        }
    }

    fn coarse(x: f32, y: f32, lens: &Lens) -> Self {
        let span = lens.travel.end() - lens.travel.start();
        // Take fewer coarse samples on slower lenses.
        let coarse = if lens.settle_frames > 1 { 96 } else { COARSE };
        let coarse_step = (coarse * span / TRAVEL).max(1);
        Self {
            x,
            y,
            positions: Self::positions(lens.travel.clone(), coarse_step),
            next: 0,
            wait: 0,
            scores: Vec::new(),
            held: 0,
            coarse_peak: None,
            travel: lens.travel.clone(),
            coarse_step,
            fine_step: (FINE * span / TRAVEL).max(1),
            skip_frames: lens.settle_frames,
        }
    }

    fn positions(range: RangeInclusive<u32>, step: u32) -> Vec<u32> {
        let end = *range.end();
        let mut positions: Vec<_> = range.step_by(step as usize).collect();
        if positions.last() != Some(&end) {
            positions.push(end);
        }
        positions
    }

    /// Fit a parabola only across an interior maximum with equally
    /// spaced neighbours. Clipped end steps and plateaus keep the sample.
    fn refine(&self, best: u32) -> u32 {
        let Some(i) = self.scores.iter().position(|&(pos, _)| pos == best) else {
            return best;
        };
        if i == 0 || i + 1 == self.scores.len() {
            return best;
        }
        let (left, a) = self.scores[i - 1];
        let (_, b) = self.scores[i];
        let (right, c) = self.scores[i + 1];
        if best - left != right - best || b <= a || b <= c {
            return best;
        }
        let offset = (c - a) / ((b - a) + (b - c)) * 0.5;
        best.saturating_add_signed((offset * (right - best) as f32).round() as i32)
    }

    /// Return the chosen focus, or set up a finer pass around the peak.
    fn finish_pass(&mut self, focus: u32) -> Option<u32> {
        let &(best, score) = self.scores.iter().max_by(|a, b| a.1.total_cmp(&b.1))?;
        // A flat patch gives no reason to move to either end of the range.
        if self.scores.iter().all(|&(_, s)| s == score) {
            return Some(self.coarse_peak.unwrap_or(focus));
        }
        if self.coarse_peak.is_some() {
            return Some(self.refine(best));
        }
        self.coarse_peak = Some(best);
        let radius = self.coarse_step.div_ceil(2);
        let start = best.saturating_sub(radius).max(*self.travel.start());
        let end = best.saturating_add(radius).min(*self.travel.end());
        self.positions = Self::positions(start..=end, self.fine_step);
        if let Err(index) = self.positions.binary_search(&best) {
            self.positions.insert(index, best);
        }
        self.scores.clear();
        self.next = 0;
        None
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
        let mut exposure = Exposure::of(20_000.0, &camera);
        device
            .expose(exposure.lines, exposure.gain)
            .map_err(failed)?;
        let mut rendering = Rendering::neutral(&camera.colour);
        match crate::profile::processing(&camera.id) {
            Ok(Some(processing)) => rendering.processing = processing,
            Ok(None) => {}
            Err(error) => eprintln!("braun: {error}: ignoring processing settings"),
        }
        let mut sweep = camera
            .lens
            .as_ref()
            .map(|lens| Sweep::coarse(0.5, 0.5, lens));
        let mut focus = camera.lens.as_ref().map_or(0, |lens| lens.start);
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
        let mut settled = false;
        // Photos asked for while the lens is still focusing.
        let mut shots = Vec::new();
        let mut sequence = 0u64;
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
                        if let Some(lens) = &camera.lens {
                            sweep = Some(Sweep::coarse(x, y, lens));
                        }
                    }
                    Request::Release(slot) => {
                        if let Some(held) = held.get_mut(slot as usize) {
                            *held = false;
                        }
                    }
                    Request::Shoot(shot, size) => shots.push((shot, size, fds)),
                }
            }
            // A photo waits for the focus sweep: it is taken at the lens's
            // sharpest position.
            if sweep.is_none() {
                for (shot, size, fds) in shots.drain(..) {
                    self.shoot(shot, size, fds, &mut device, exposure, &rendering)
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
                    exposure.digital,
                    self.zoom,
                    &tone,
                );
                let (w, h) = (preview.width, preview.height);
                let preview = cpu_preview.insert(preview);
                (preview.bgra.as_slice(), w, h, stats)
            };
            since_exposure += 1;
            if since_exposure >= AE_EVERY {
                match isp::meter(&stats, exposure, &camera) {
                    Some(next) => {
                        exposure = next;
                        device
                            .expose(exposure.lines, exposure.gain)
                            .map_err(failed)?;
                        since_exposure = 0;
                        settled = false;
                    }
                    None => settled = true,
                }
            }
            isp::balance(&stats, &mut rendering, &camera.colour, exposure.digital);
            if let Some(active) = &mut sweep {
                if !settled && active.held < SWEEP_HOLD {
                    active.held += 1;
                } else if step_sweep(active, bgra, pw, ph, &device, &mut focus).map_err(failed)? {
                    sweep = None;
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
    if sweep.next == sweep.positions.len()
        && let Some(best) = sweep.finish_pass(*focus)
    {
        device.focus(best)?;
        *focus = best;
        return Ok(true);
    }
    let at = sweep.positions[sweep.next];
    device.focus(at)?;
    sweep.next += 1;
    sweep.wait = sweep.skip_frames;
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

#[cfg(test)]
mod tests {
    use super::{Lens, Sweep};

    fn sweep(min: u32, max: u32) -> Sweep {
        let lens = Lens {
            entity: String::new(),
            settle_frames: 1,
            travel: min..=max,
            start: min + (max - min) / 2,
        };
        Sweep::coarse(0.5, 0.5, &lens)
    }

    #[test]
    fn coarse_covers_both_stops_even_for_short_travel() {
        for (min, max) in [(0, 1023), (37, 821), (17, 19), (10, 10)] {
            let pass = sweep(min, max);
            assert_eq!(pass.positions.first(), Some(&min));
            assert_eq!(pass.positions.last(), Some(&max));
            assert!(pass.positions.windows(2).all(|p| p[0] < p[1]));
        }
    }

    #[test]
    fn fine_rechecks_the_coarse_peak_and_reaches_the_stops() {
        for peak in [480, 0, 1023] {
            let mut pass = sweep(0, 1023);
            for _ in 0..2 {
                pass.scores = pass
                    .positions
                    .iter()
                    .map(|&p| (p, 1024.0 - p.abs_diff(peak) as f32))
                    .collect();
                if pass.coarse_peak.is_some() {
                    assert_eq!(pass.finish_pass(511), Some(peak));
                } else {
                    assert_eq!(pass.finish_pass(511), None);
                    assert!(pass.positions.contains(&peak));
                    assert!(pass.positions.windows(2).all(|p| p[0] < p[1]));
                    assert!(pass.positions.iter().all(|p| pass.travel.contains(p)));
                }
            }
        }
    }

    #[test]
    fn fine_resolves_a_peak_between_steps() {
        let mut pass = sweep(0, 1023);
        pass.coarse_peak = Some(560);
        pass.scores = vec![(520, 424.), (536, 936.), (552, 936.)];
        assert_eq!(pass.refine(536), 536);
        pass.scores = vec![(520, 516.), (536, 964.), (552, 900.)];
        assert_eq!(pass.finish_pass(511), Some(542));
        pass.scores[2].0 = 548;
        assert_eq!(pass.finish_pass(511), Some(536));
    }

    #[test]
    fn slower_lens_fits_the_preview_budget_even_after_an_exposure_hold() {
        let lens = Lens {
            entity: String::new(),
            settle_frames: 2,
            travel: 0..=1023,
            start: 511,
        };
        let coarse = Sweep::coarse(0.5, 0.5, &lens);
        assert_eq!(coarse.skip_frames, 2);
        for &peak in &coarse.positions {
            let mut pass = Sweep::coarse(0.5, 0.5, &lens);
            pass.scores = vec![(0, 0.), (peak, 1.)];
            pass.finish_pass(511);
            let moves = coarse.positions.len() + pass.positions.len() + 1;
            let frames = super::SWEEP_HOLD + 1 + moves * (1 + pass.skip_frames);
            assert!(frames <= super::FOCUS_PREVIEW_FRAMES);
        }
    }

    #[test]
    fn flat_scores_keep_the_last_focus() {
        let mut pass = sweep(0, 1023);
        pass.scores = pass.positions.iter().map(|&p| (p, 0.0)).collect();
        assert_eq!(pass.finish_pass(611), Some(611));
        pass.scores[6].1 = 1.0;
        assert_eq!(pass.finish_pass(611), None);
        pass.scores = pass.positions.iter().map(|&p| (p, 0.5)).collect();
        assert_eq!(pass.finish_pass(611), Some(480));
    }
}
