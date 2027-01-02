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
    self, CaptureConfig, CaptureMode, FlashMode, FocusMode, OrientationMode, Reply, Request,
    Shared, Telemetry, WbMode,
};

/// Frames the sensor takes to apply new exposure controls, plus one.
const SETTLE: usize = 3;
/// Auto exposure looks again after this many frames, once the last change
/// has landed.
const AE_EVERY: usize = 3;
/// Emit live telemetry every N frames (and immediately on control changes).
const TELEMETRY_EVERY: usize = 6;
/// Continuous AF: check scene stability every N frames, requiring 2 consecutive
/// triggers so dim-room noise never causes focus hunting.
const CAF_CHECK_EVERY: u64 = 5;
const CAF_COOLDOWN_AUTO: Duration = Duration::from_millis(1000);
const CAF_COOLDOWN_CONTINUOUS: Duration = Duration::from_millis(650);
const CAF_TAP_HOLD: Duration = Duration::from_secs(2);
/// Coarse focus sweep covers the lens travel in ~16 steps (fine refines at 1/4
/// coarse step, then finishes with parabolic 3-point sub-step interpolation).
const COARSE_STEPS: u32 = 16;
const FINE_DIV: u32 = 4;
const HILL_STEPS: u32 = 28;
/// Maximum frames an AF search holds while auto exposure makes an initial big
/// jump. The focus metric is luminance-normalized, so a short hold is enough.
const SWEEP_HOLD: usize = 6;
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
        orientation: OrientationMode::Device,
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

/// Whether a preview exposure + subject demand represents a low-light scene
/// where optional low-light brightening should engage.
fn needs_low_light_brighten(preview: Exposure, unmet_demand: f32) -> bool {
    preview.gain >= 3.0 || preview.digital > 1.05 || unmet_demand > 1.35
}

/// Builds a handheld-safe scene-adaptive burst plan `(Exposure, count)` and
/// returns `(groups, effective_base_exposure, brighten_applied)`.
///
/// Normal HDR/DRO bursts stay at the 30 fps preview shutter (`<= 33 ms`) and
/// preserve preview brightness. Night mode and optional low-light brightening
/// extend optical exposure via `max_burst_lines` to gather real photons, scale
/// target exposure smoothly from `unmet_demand` when `want_brighten` is active
/// in a dark scene, and add multi-stop 30 fps short brackets whenever bright
/// screens, lamps, or windows would clip at the primary burst exposure.
fn burst_plan(
    preview: Exposure,
    mode: CaptureMode,
    peak_high: f32,
    unmet_demand: f32,
    want_brighten: bool,
    max_burst_lines: u32,
    camera: &Camera,
) -> (Vec<(Exposure, usize)>, Exposure, bool) {
    if mode == CaptureMode::Fast {
        return (vec![(preview, 1)], preview, false);
    }
    let night = mode == CaptureMode::Night;
    let brighten_active = want_brighten && needs_low_light_brighten(preview, unmet_demand);
    let preview_total = preview.total(camera);
    let preview_sensor = preview.on_sensor(camera);
    let exposure_boost = if brighten_active {
        let need = unmet_demand.clamp(1.0, 8.0);
        if night {
            need.powf(0.72).clamp(1.0, 3.8)
        } else {
            need.powf(0.65).clamp(1.0, 2.8)
        }
    } else {
        1.0
    };
    let primary = Exposure::of_max_lines(preview_total * exposure_boost, max_burst_lines, camera);
    if mode == CaptureMode::Dro {
        let n = if brighten_active { 4 } else { 2 };
        return (vec![(primary, n)], primary, brighten_active);
    }

    let primary_sensor = primary.on_sensor(camera);
    let boost = (primary_sensor / preview_sensor.max(1.0)).max(1.0);
    let predicted_peak = peak_high * boost;
    let has_mid_hi = predicted_peak >= 0.60;
    let has_strong_hi = predicted_peak >= 1.35 || peak_high >= 0.88;
    let has_extreme_hi = (night || brighten_active)
        && (predicted_peak >= 2.0 || (boost >= 2.5 && peak_high >= 0.70));
    let has_ultra_hi = (night || brighten_active)
        && (predicted_peak >= 5.0 || (boost >= 4.0 && peak_high >= 0.88));

    let n_main = if night && brighten_active {
        12
    } else if night || brighten_active {
        10
    } else {
        8
    };
    let mut plan = Vec::with_capacity(5);
    plan.push((primary, n_main));

    if has_mid_hi {
        let short_frames = if night || brighten_active { 3 } else { 4 };
        let mut prev_sensor = primary_sensor;
        let steps = [
            (true, short_frames),
            (has_strong_hi, short_frames),
            (has_extreme_hi, short_frames),
            (has_ultra_hi, 2),
        ];
        for (enabled, count) in steps {
            if !enabled {
                break;
            }
            let next = Exposure::of(prev_sensor * 0.25, camera);
            let next_sensor = next.on_sensor(camera);
            if next_sensor < prev_sensor * 0.75 {
                plan.push((next, count));
                prev_sensor = next_sensor;
            } else {
                break;
            }
        }
    }

    (plan, primary, brighten_active)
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

/// Effective clockwise photo rotation when the device is held `device_turn`
/// degrees clockwise from upright (`0`, `90`, `180`, `270`). The two cameras
/// see a turn in opposite directions. Mirroring comes last.
fn rotation_for_turn(mount: u32, facing: Facing, device_turn: u16) -> Option<u32> {
    let turn = u32::from(OrientationMode::normalize_turn(device_turn));
    match facing {
        Facing::Back => Some((mount + turn) % 360),
        Facing::Front => Some((mount + 360 - turn) % 360),
        Facing::External => None,
    }
}

/// The two cameras see a turn in opposite directions. Mirroring comes last.
fn rotation(mount: u32, facing: Facing, edge: &str) -> Option<u32> {
    let device_turn = match edge {
        "normal" => 0,
        "left-up" => 90,
        "bottom-up" => 180,
        "right-up" => 270,
        _ => return None,
    };
    rotation_for_turn(mount, facing, device_turn)
}

#[test]
fn focus_tracks_the_same_cell_after_a_turn() {
    let lens = Lens {
        entity: String::new(),
        travel: 0..=1023,
        start: 511,
    };
    let mut active = Sweep::coarse(0.5, 0.5, lens.start, &lens);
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

    for (turn, back, front) in [(0, 270, 90), (90, 0, 0), (180, 90, 270), (270, 180, 180)] {
        assert_eq!(rotation_for_turn(270, Facing::Back, turn), Some(back));
        assert_eq!(rotation_for_turn(90, Facing::Front, turn), Some(front));
    }
    assert_eq!(rotation_for_turn(270, Facing::Back, 450), Some(0));
    assert_eq!(rotation_for_turn(270, Facing::External, 90), None);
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

/// Adaptive VCM settle frames: 0 when already at target, 2 for a large jump
/// across > 33% of lens travel (lets mechanical ringing damp), 1 otherwise.
fn settle_frames(from: u32, to: u32, span: u32) -> usize {
    if from == to {
        0
    } else if from.abs_diff(to).saturating_mul(3) > span.max(1) {
        2
    } else {
        1
    }
}

/// Parabolic 3-point quadratic sub-step peak interpolation on `(pos, score)`
/// pairs sorted by position.
fn parabolic_peak(scores: &[(u32, f32)], best_idx: usize) -> u32 {
    if scores.is_empty() {
        return 0;
    }
    let best_pos = scores[best_idx].0;
    if best_idx == 0 || best_idx + 1 >= scores.len() {
        return best_pos;
    }
    let (p0, s0) = scores[best_idx - 1];
    let (p1, s1) = scores[best_idx];
    let (p2, s2) = scores[best_idx + 1];
    if s1 < s0 || s1 < s2 || p2 <= p0 {
        return best_pos;
    }
    let denom = s0 - 2.0 * s1 + s2;
    if denom >= -1e-7 {
        return best_pos;
    }
    let delta = (0.5 * (s0 - s2) / denom).clamp(-0.5, 0.5);
    let step = (p2 - p0) as f32 * 0.5;
    (p1 as f32 + delta * step)
        .round()
        .clamp(p0 as f32, p2 as f32) as u32
}

/// Builds an inclusive, deduplicated sweep grid across `lo..=hi` with `step`,
/// ordered from whichever endpoint is closer to `current`.
fn sweep_grid(lo: u32, hi: u32, step: u32, current: u32) -> Vec<u32> {
    let step = step.max(1) as usize;
    let mut pts: Vec<u32> = (lo..=hi).step_by(step).collect();
    if pts.last().copied() != Some(hi) {
        pts.push(hi);
    }
    if current.abs_diff(hi) < current.abs_diff(lo) {
        pts.reverse();
    }
    pts
}

enum AfPhase {
    /// Local 3-point probe around current lens position (CAF / quick refocus).
    HillProbe {
        center: u32,
        center_score: Option<f32>,
        plus_pos: u32,
        plus_score: Option<f32>,
        minus_pos: u32,
        step: u32,
    },
    /// Monotonic hill-climb along `dir` (+1 or -1) with gentle step acceleration.
    HillClimb {
        dir: i32,
        step: u32,
        best_pos: u32,
        best_score: f32,
        falling: usize,
        steps_taken: u32,
    },
    /// Coarse sweep from the nearest rail with early unimodal peak stopping.
    Coarse {
        positions: Vec<u32>,
        next: usize,
        scores: Vec<(u32, f32)>,
        best_idx: usize,
        min_score: f32,
        falling: usize,
    },
    /// Fine bracket refinement ending with parabolic sub-step interpolation.
    Fine {
        positions: Vec<u32>,
        next: usize,
        scores: Vec<(u32, f32)>,
    },
}

enum AfAction {
    Move(u32, usize),
    Done(u32),
}

struct Sweep {
    x: f32,
    y: f32,
    /// Position currently being measured (or moved to).
    target: u32,
    /// Frames to skip before the next measurement.
    wait: usize,
    /// Frames held back while auto exposure makes an initial large step.
    held: usize,
    /// Consecutive frames deferred because exposure changed mid-step.
    ae_defers: usize,
    /// Whether the first move of this search has been issued.
    started: bool,
    travel: RangeInclusive<u32>,
    coarse_step: u32,
    fine_step: u32,
    phase: AfPhase,
}

impl Sweep {
    /// Keep a tap on the same part of the sensor during a turn.
    fn turn(&mut self, from: u32, to: u32, mirror: bool) {
        (self.x, self.y) = turn_point(self.x, self.y, from, to, mirror);
    }

    fn steps_for(lens: &Lens) -> (u32, u32, u32) {
        let span = lens.travel.end().saturating_sub(*lens.travel.start());
        let coarse_step = (span / COARSE_STEPS).max(1);
        let fine_step = (coarse_step / FINE_DIV).max(1);
        let hill_step = (span / HILL_STEPS).max(fine_step);
        (coarse_step, fine_step, hill_step)
    }

    /// Full smart coarse-to-fine search starting from the rail nearest `current`.
    fn coarse(x: f32, y: f32, current: u32, lens: &Lens) -> Self {
        let (coarse_step, fine_step, _) = Self::steps_for(lens);
        let positions = sweep_grid(
            *lens.travel.start(),
            *lens.travel.end(),
            coarse_step,
            current,
        );
        let first = positions[0];
        Self {
            x,
            y,
            target: first,
            wait: 0,
            held: 0,
            ae_defers: 0,
            started: false,
            travel: lens.travel.clone(),
            coarse_step,
            fine_step,
            phase: AfPhase::Coarse {
                positions,
                next: 0,
                scores: Vec::new(),
                best_idx: 0,
                min_score: f32::MAX,
                falling: 0,
            },
        }
    }

    /// Local hill-climbing refocus around `current` (fast, zero full-range
    /// pumping; falls back automatically to `coarse` if local contrast is flat).
    fn hill_climb(x: f32, y: f32, current: u32, lens: &Lens) -> Self {
        let (coarse_step, fine_step, hill_step) = Self::steps_for(lens);
        let lo = *lens.travel.start();
        let hi = *lens.travel.end();
        let center = current.clamp(lo, hi);
        let plus_pos = center.saturating_add(hill_step).min(hi);
        let minus_pos = center.saturating_sub(hill_step).max(lo);
        Self {
            x,
            y,
            target: center,
            wait: 0,
            held: 0,
            ae_defers: 0,
            started: true,
            travel: lens.travel.clone(),
            coarse_step,
            fine_step,
            phase: AfPhase::HillProbe {
                center,
                center_score: None,
                plus_pos,
                plus_score: None,
                minus_pos,
                step: hill_step,
            },
        }
    }

    fn span(&self) -> u32 {
        self.travel.end().saturating_sub(*self.travel.start())
    }

    fn start_fine(&mut self, best: u32, half_width: u32, current: u32) -> AfAction {
        // Keep the fine bracket tight (~5 points) and finish with 3-point
        // parabolic interpolation for sub-step accuracy in ~8-10 frames.
        let half = half_width.min(self.coarse_step).max(self.fine_step * 2);
        let lo = best.saturating_sub(half).max(*self.travel.start());
        let hi = best.saturating_add(half).min(*self.travel.end());
        let step = ((hi.saturating_sub(lo)) / 4).max(self.fine_step);
        let positions = sweep_grid(lo, hi, step, current);
        if positions.len() <= 1 {
            return AfAction::Done(best);
        }
        let first = positions[0];
        let wait = settle_frames(current, first, self.span());
        self.target = first;
        self.phase = AfPhase::Fine {
            positions,
            next: 1,
            scores: Vec::new(),
        };
        AfAction::Move(first, wait)
    }

    fn start_coarse(&mut self, current: u32) -> AfAction {
        let positions = sweep_grid(
            *self.travel.start(),
            *self.travel.end(),
            self.coarse_step,
            current,
        );
        let first = positions[0];
        let wait = settle_frames(current, first, self.span());
        self.target = first;
        self.started = true;
        self.phase = AfPhase::Coarse {
            positions,
            next: 1,
            scores: Vec::new(),
            best_idx: 0,
            min_score: f32::MAX,
            falling: 0,
        };
        AfAction::Move(first, wait)
    }

    /// Advances the AF state machine with the focus `score` measured at `current`.
    fn advance(&mut self, score: f32, current: u32) -> AfAction {
        let lo = *self.travel.start();
        let hi = *self.travel.end();
        if lo == hi {
            return AfAction::Done(lo);
        }
        if !self.started {
            self.started = true;
            if let AfPhase::Coarse {
                positions, next, ..
            } = &mut self.phase
            {
                let first = positions[0];
                *next = 1;
                self.target = first;
                let wait = settle_frames(current, first, self.span());
                return AfAction::Move(first, wait);
            }
        }

        let span = self.span();
        match &mut self.phase {
            AfPhase::HillProbe {
                center,
                center_score,
                plus_pos,
                plus_score,
                minus_pos,
                step,
            } => {
                if center_score.is_none() {
                    *center_score = Some(score);
                    if *plus_pos != *center {
                        let next = *plus_pos;
                        self.target = next;
                        return AfAction::Move(next, settle_frames(current, next, span));
                    }
                    *plus_score = Some(score);
                    if *minus_pos != *center {
                        let next = *minus_pos;
                        self.target = next;
                        return AfAction::Move(next, settle_frames(current, next, span));
                    }
                    return AfAction::Done(*center);
                }
                if plus_score.is_none() {
                    *plus_score = Some(score);
                    if *minus_pos != *center {
                        let next = *minus_pos;
                        self.target = next;
                        return AfAction::Move(next, settle_frames(current, next, span));
                    }
                }
                let c_pos = *center;
                let c_sc = center_score.unwrap_or(0.0);
                let p_pos = *plus_pos;
                let p_sc = plus_score.unwrap_or(c_sc);
                let m_pos = *minus_pos;
                let m_sc = if m_pos != c_pos { score } else { c_sc };
                let step_sz = *step;

                // Already seated on a crisp local peak: fit parabola directly.
                let min_side = p_sc.min(m_sc);
                if c_sc >= p_sc * 1.02 && c_sc >= m_sc * 1.02 && c_sc > min_side * 1.04 + 1e-4 {
                    let mut pts = vec![(m_pos, m_sc), (c_pos, c_sc), (p_pos, p_sc)];
                    pts.sort_by_key(|&(pos, _)| pos);
                    pts.dedup_by_key(|p| p.0);
                    let best_idx = pts
                        .iter()
                        .enumerate()
                        .max_by(|(_, a), (_, b)| a.1.total_cmp(&b.1))
                        .map_or(0, |(i, _)| i);
                    return AfAction::Done(parabolic_peak(&pts, best_idx));
                }

                // Clear upward slope on one side: climb monotonically.
                if p_sc > c_sc * 1.04 && p_sc >= m_sc {
                    let next_step = (step_sz * 3 / 2).max(step_sz + 1).min(self.coarse_step * 2);
                    let next_pos = p_pos.saturating_add(next_step).min(hi);
                    if next_pos == p_pos {
                        return self.start_fine(p_pos, step_sz.max(self.coarse_step), current);
                    }
                    self.target = next_pos;
                    self.phase = AfPhase::HillClimb {
                        dir: 1,
                        step: next_step,
                        best_pos: p_pos,
                        best_score: p_sc,
                        falling: 0,
                        steps_taken: 1,
                    };
                    return AfAction::Move(next_pos, settle_frames(current, next_pos, span));
                }
                if m_sc > c_sc * 1.04 {
                    let next_step = (step_sz * 3 / 2).max(step_sz + 1).min(self.coarse_step * 2);
                    let next_pos = m_pos.saturating_sub(next_step).max(lo);
                    if next_pos == m_pos {
                        return self.start_fine(m_pos, step_sz.max(self.coarse_step), current);
                    }
                    self.target = next_pos;
                    self.phase = AfPhase::HillClimb {
                        dir: -1,
                        step: next_step,
                        best_pos: m_pos,
                        best_score: m_sc,
                        falling: 0,
                        steps_taken: 1,
                    };
                    return AfAction::Move(next_pos, settle_frames(current, next_pos, span));
                }

                // Flat or heavily defocused: escalate seamlessly to smart coarse sweep.
                self.start_coarse(current)
            }
            AfPhase::HillClimb {
                dir,
                step,
                best_pos,
                best_score,
                falling,
                steps_taken,
            } => {
                let at = self.target;
                let mut cur_step = *step;
                let mut cur_best = *best_pos;
                let cur_dir = *dir;
                let mut hit_peak = false;
                if score > *best_score {
                    *best_pos = at;
                    *best_score = score;
                    cur_best = at;
                    *falling = 0;
                    *step = (cur_step * 3 / 2)
                        .max(cur_step + 1)
                        .min(self.coarse_step * 2);
                    cur_step = *step;
                } else if score < *best_score * 0.90 || *falling >= 1 {
                    hit_peak = true;
                } else {
                    *falling += 1;
                }
                *steps_taken += 1;
                let next_pos = if cur_dir > 0 {
                    at.saturating_add(cur_step).min(hi)
                } else {
                    at.saturating_sub(cur_step).max(lo)
                };
                if hit_peak || next_pos == at || *steps_taken >= 10 {
                    let half_w = cur_step.max(self.coarse_step);
                    return self.start_fine(cur_best, half_w, current);
                }
                self.target = next_pos;
                AfAction::Move(next_pos, settle_frames(current, next_pos, span))
            }
            AfPhase::Coarse {
                positions,
                next,
                scores,
                best_idx,
                min_score,
                falling,
            } => {
                let at = self.target;
                let prev_score = scores.last().map(|s| s.1);
                let idx = scores.len();
                scores.push((at, score));
                if score < *min_score {
                    *min_score = score;
                }
                if idx == 0 || score > scores[*best_idx].1 {
                    *best_idx = idx;
                    *falling = 0;
                } else if prev_score.is_some_and(|p| score <= p) {
                    *falling += 1;
                } else {
                    *falling = 0;
                }

                let best_score = scores[*best_idx].1;
                let best_pos = scores[*best_idx].0;
                let n = scores.len();
                let interior_peak_done = n >= 5
                    && *best_idx > 0
                    && best_score > *min_score * 1.35 + 0.02
                    && score < best_score * 0.78
                    && *falling >= 2;
                let rail_peak_done =
                    n >= 4 && *best_idx == 0 && best_score > score * 1.45 + 0.02 && *falling >= 3;

                if *next >= positions.len() || interior_peak_done || rail_peak_done {
                    return self.start_fine(best_pos, self.coarse_step, current);
                }
                let next_pos = positions[*next];
                *next += 1;
                self.target = next_pos;
                AfAction::Move(next_pos, settle_frames(current, next_pos, span))
            }
            AfPhase::Fine {
                positions,
                next,
                scores,
            } => {
                scores.push((self.target, score));
                if *next >= positions.len() {
                    scores.sort_by_key(|&(pos, _)| pos);
                    let best_idx = scores
                        .iter()
                        .enumerate()
                        .max_by(|(_, a), (_, b)| a.1.total_cmp(&b.1))
                        .map_or(0, |(i, _)| i);
                    return AfAction::Done(parabolic_peak(scores, best_idx));
                }
                let next_pos = positions[*next];
                *next += 1;
                self.target = next_pos;
                AfAction::Move(next_pos, settle_frames(current, next_pos, span))
            }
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
    orientation: OrientationMode,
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
        let _npu_guard = crate::npu::SessionGuard::new();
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
                Request::SetOrientation(mode) => self.orientation = mode,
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
                (!self.af_lock).then(|| Sweep::coarse(0.5, 0.5, lens.start, lens)),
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
        let mut caf_baseline: Option<(f32, f32, Option<[f32; isp::ZONES_X * isp::ZONES_Y]>)> = None;
        let mut caf_trigger_streak = 0u32;
        let mut caf_needs_refocus = false;
        let mut caf_last_sweep = Instant::now();
        let mut af_target = (0.5f32, 0.5f32);
        let mut af_tap_at: Option<Instant> = None;
        let mut last_high: f32 = 0.0;
        let mut last_demand: f32 = 1.0;
        loop {
            if WANTED.load(Ordering::SeqCst) != self.id {
                tell(
                    &self.socket,
                    &Reply::Failed(0, "another app took the camera".into()),
                );
                return Ok(Stop::Close);
            }
            let desired_preview_rotation = match self.orientation {
                OrientationMode::Device => sensors
                    .as_ref()
                    .and_then(|sensors| sensors.cached_property::<String>("Orientation").ok()?)
                    .and_then(|edge| rotation(camera.rotation, camera.facing, &edge)),
                OrientationMode::FixedPreview { .. } => Some(camera.rotation),
            };
            if let Some(turn) = desired_preview_rotation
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
                af_target = turn_point(
                    af_target.0,
                    af_target.1,
                    device.camera.rotation,
                    turn,
                    camera.mirror,
                );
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
                            sweep = Some(Sweep::coarse(x, y, focus, lens));
                            af_target = (x, y);
                            af_tap_at = Some(Instant::now());
                            caf_baseline = None;
                            caf_trigger_streak = 0;
                            caf_needs_refocus = false;
                            telemetry_dirty = true;
                        }
                    }
                    Request::Release(slot) => {
                        if let Some(held) = held.get_mut(slot as usize) {
                            *held = false;
                        }
                    }
                    Request::Shoot(shot, size) => {
                        if caf_needs_refocus
                            && sweep.is_none()
                            && !self.af_lock
                            && matches!(self.focus_mode, FocusMode::Auto | FocusMode::Continuous)
                            && let Some(lens) = &camera.lens
                        {
                            sweep = Some(Sweep::hill_climb(af_target.0, af_target.1, focus, lens));
                            caf_baseline = None;
                            caf_trigger_streak = 0;
                            caf_needs_refocus = false;
                            caf_last_sweep = Instant::now();
                            telemetry_dirty = true;
                        }
                        shots.push((shot, size, fds));
                    }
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
                                        sweep = Some(Sweep::coarse(0.5, 0.5, focus, lens));
                                        af_target = (0.5, 0.5);
                                        af_tap_at = None;
                                        caf_baseline = None;
                                        caf_trigger_streak = 0;
                                        caf_needs_refocus = false;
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
                    Request::SetOrientation(mode) => {
                        self.orientation = mode;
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
                        camera.rotation,
                        &mut device,
                        exposure,
                        last_high,
                        last_demand,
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

            last_high = stats.peak_high;
            let spot_luma = self
                .meter_point
                .and_then(|(mx, my)| isp::spot_luminance(bgra, pw, ph, mx, my));
            last_demand =
                isp::unmet_demand(&stats, rendering.wb, exposure.digital, self.ev, spot_luma);
            let full_manual = self.manual_exposure_us.is_some() && self.manual_gain.is_some();
            if self.ae_lock || full_manual {
                settled = true;
            } else {
                since_exposure += 1;
                if since_exposure >= AE_EVERY {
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
            isp::update_preview_ltm(&stats, &mut rendering, exposure.gain, exposure.digital);
            let iso = (exposure.gain * exposure.digital).max(1.0);
            if let Some(active) = &mut sweep {
                if !settled && active.held < SWEEP_HOLD {
                    active.held += 1;
                } else if since_exposure == 0 && active.wait == 0 && active.ae_defers < 2 {
                    // Exposure just stepped on this frame; skip 1 frame so the
                    // brightness transition does not bias the focus score.
                    active.ae_defers += 1;
                } else {
                    active.ae_defers = 0;
                    if step_sweep(active, bgra, pw, ph, iso, &device, &mut focus).map_err(failed)? {
                        sweep = None;
                        caf_last_sweep = Instant::now();
                        caf_baseline = None;
                        caf_trigger_streak = 0;
                        caf_needs_refocus = false;
                        telemetry_dirty = true;
                    }
                }
            } else if matches!(self.focus_mode, FocusMode::Auto | FocusMode::Continuous)
                && !self.af_lock
                && settled
                && shots.is_empty()
                && sequence.is_multiple_of(CAF_CHECK_EVERY)
                && let Some(lens) = &camera.lens
            {
                let sharp = isp::focus_score(bgra, pw, ph, af_target.0, af_target.1, iso);
                let luma = stats.mean;
                let sig = stats.scene_signature();
                match &caf_baseline {
                    None => {
                        caf_baseline = Some((sharp, luma, sig));
                        caf_trigger_streak = 0;
                        caf_needs_refocus = false;
                    }
                    Some((base_sharp, base_luma, base_sig)) => {
                        let sig_diff = base_sig
                            .as_ref()
                            .zip(sig.as_ref())
                            .map_or(0.0, |(a, b)| isp::signature_diff(a, b));
                        let tap_held = self.focus_mode == FocusMode::Auto && af_tap_at.is_some();
                        let tap_grace = af_tap_at.is_some_and(|t| t.elapsed() < CAF_TAP_HOLD);
                        let (sig_thresh, sharp_drop) = if tap_held {
                            (0.22, 0.55)
                        } else if self.focus_mode == FocusMode::Continuous {
                            (0.12, 0.72)
                        } else {
                            (0.15, 0.68)
                        };
                        let sharp_changed =
                            sharp < base_sharp * sharp_drop || sharp > base_sharp * 1.55;
                        let luma_changed = (luma - base_luma).abs() > base_luma.max(0.025) * 0.28;
                        let scene_changed = sig_diff >= sig_thresh || sharp_changed || luma_changed;
                        if scene_changed && !tap_grace {
                            caf_trigger_streak += 1;
                            caf_needs_refocus = sharp < base_sharp * 0.65 || sig_diff >= 0.22;
                        } else {
                            caf_trigger_streak = 0;
                            caf_needs_refocus = false;
                        }
                        let cooldown = if self.focus_mode == FocusMode::Continuous {
                            CAF_COOLDOWN_CONTINUOUS
                        } else {
                            CAF_COOLDOWN_AUTO
                        };
                        if caf_trigger_streak >= 2 && caf_last_sweep.elapsed() >= cooldown {
                            // Once a tapped scene moves away, resume center tracking.
                            if tap_held {
                                af_target = (0.5, 0.5);
                                af_tap_at = None;
                            }
                            sweep = Some(Sweep::hill_climb(af_target.0, af_target.1, focus, lens));
                            caf_baseline = None;
                            caf_trigger_streak = 0;
                            caf_needs_refocus = false;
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
        mount_rotation: u32,
        device: &mut Device,
        exposure: Exposure,
        highlight_level: f32,
        unmet_demand: f32,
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

        let manual_exp = self.manual_exposure_us.is_some() || self.manual_gain.is_some();
        let want_brighten = self.capture_config.brighten_low_light && !manual_exp;
        struct ShotBurst {
            raw_frame: Option<Vec<u8>>,
            groups: Vec<Group>,
            exposure: Exposure,
            brighten: bool,
        }
        let capture_result: std::io::Result<ShotBurst> = (|| {
            let raw_frame = if dng.is_some() {
                Some(device.frame()?.data.to_vec())
            } else {
                None
            };
            let (groups, burst_exp, brighten_applied) = if self.capture_config.mode
                == CaptureMode::Fast
                && let Some(ref rf) = raw_frame
            {
                (
                    vec![Group {
                        exposure: exposure.on_sensor(&device.camera),
                        frames: vec![rf.clone()],
                    }],
                    exposure,
                    false,
                )
            } else {
                burst(
                    device,
                    exposure,
                    self.capture_config.mode,
                    highlight_level,
                    unmet_demand,
                    want_brighten,
                )?
            };
            Ok(ShotBurst {
                raw_frame,
                groups,
                exposure: burst_exp,
                brighten: brighten_applied,
            })
        })();
        if strobe_fired && let Some(led) = flash_led.as_mut() {
            let _ = led.strobe_off();
        }
        let ShotBurst {
            raw_frame,
            groups,
            exposure: burst_exp,
            brighten: brighten_applied,
        } = capture_result?;

        tell(&self.socket, &Reply::Captured(shot));
        let camera = match self.orientation {
            OrientationMode::Device => device.camera.clone(),
            OrientationMode::FixedPreview { device_turn } => {
                let mut oriented = (*device.camera).clone();
                if let Some(turn) = rotation_for_turn(mount_rotation, oriented.facing, device_turn)
                {
                    oriented.rotation = turn;
                }
                Arc::new(oriented)
            }
        };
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
            brighten_low_light: brighten_applied,
            npu_denoise: self.capture_config.npu_denoise,
            exif: Some(meta.clone()),
            sensor_gain: burst_exp.gain,
            gpu: gpu(),
        };
        let mode = self.capture_config.mode;
        std::thread::spawn(move || {
            let result: Result<(), String> = (|| {
                if let Some((raw_file, notes_file)) = raw_dump {
                    write_raw_dump(
                        &groups,
                        stride,
                        &camera,
                        raw_file,
                        notes_file,
                        burst_exp,
                        base,
                        mode,
                        brighten_applied,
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

/// Measures the frame for the AF search and advances the lens; returns true
/// once the lens is locked at the sharpest position found.
fn step_sweep(
    sweep: &mut Sweep,
    bgra: &[u8],
    width: usize,
    height: usize,
    iso: f32,
    device: &Device,
    focus: &mut u32,
) -> std::io::Result<bool> {
    if sweep.wait > 0 {
        sweep.wait -= 1;
        return Ok(false);
    }
    let score = if sweep.started {
        isp::focus_score(bgra, width, height, sweep.x, sweep.y, iso)
    } else {
        0.0
    };
    match sweep.advance(score, *focus) {
        AfAction::Move(pos, wait) => {
            if pos != *focus {
                device.focus(pos)?;
                *focus = pos;
            }
            sweep.wait = wait;
            Ok(false)
        }
        AfAction::Done(best) => {
            if best != *focus {
                device.focus(best)?;
                *focus = best;
            }
            Ok(true)
        }
    }
}

/// Takes the scene-adaptive bracketed burst for `mode`, extending `VBLANK`
/// when available to collect longer real optical exposures in low light.
fn burst(
    device: &mut Device,
    exposure: Exposure,
    mode: CaptureMode,
    highlight_level: f32,
    unmet_demand: f32,
    want_brighten: bool,
) -> std::io::Result<(Vec<Group>, Exposure, bool)> {
    let camera = device.camera.clone();
    let brighten_dark = want_brighten && needs_low_light_brighten(exposure, unmet_demand);
    let max_burst_lines = device.max_burst_lines(mode == CaptureMode::Night, brighten_dark);
    let (plan, burst_exp, brighten_applied) = burst_plan(
        exposure,
        mode,
        highlight_level,
        unmet_demand,
        want_brighten,
        max_burst_lines,
        &camera,
    );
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
    Ok((groups, burst_exp, brighten_applied))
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
    brighten: bool,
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
        crate::camera::Pipeline::Csis => "csis",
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
    if brighten {
        text.push_str("brighten 1\n");
    }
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

        // With 50 ms OIS VBLANK available and low peak highlights (0.25), Night
        // mode without brightening preserves preview total and skips short brackets.
        let (plan, base_exp, brightened) =
            burst_plan(preview, CaptureMode::Night, 0.25, 1.0, false, 5_000, &cam);
        assert!(!brightened);
        assert_eq!(plan.len(), 1);
        assert_eq!(base_exp.lines, 5_000);
        assert!(base_exp.digital < preview.digital);
        assert_eq!(plan[0].1, 10);

        // A small bright tablet/monitor screen (peak_high = 0.50) boosted 1.5x
        // to 50 ms predicts clipping (0.75 >= 0.60), so Night adds a 0.25x bracket.
        let (screen_plan, _, _) =
            burst_plan(preview, CaptureMode::Night, 0.50, 1.0, false, 5_000, &cam);
        assert_eq!(screen_plan.len(), 2);

        // With strong backlit highlights (0.96), HDR shoots 3 brackets at 33 ms.
        let bright = Exposure::of(33_170.0, &cam);
        let (hdr_plan, _, hdr_brightened) =
            burst_plan(bright, CaptureMode::Hdr, 0.96, 1.0, true, 3_317, &cam);
        assert!(
            !hdr_brightened,
            "bright daylight must not engage low-light brighten"
        );
        assert_eq!(hdr_plan.len(), 3);
        assert!(hdr_plan[1].0.on_sensor(&cam) < hdr_plan[0].0.on_sensor(&cam));
        assert!(hdr_plan[2].0.on_sensor(&cam) < hdr_plan[1].0.on_sensor(&cam));

        // Pitch-dark room at preview ceiling with a glowing monitor and
        // brightening active: uses 200 ms optical shutter, boosts total exposure
        // cleanly above preview ceiling, and adds deep 30 fps short brackets.
        let ceiling = Exposure::of(33_170.0 * 15.9375 * 12.0, &cam);
        let (night_plan, night_exp, night_brightened) =
            burst_plan(ceiling, CaptureMode::Night, 0.90, 7.0, true, 20_000, &cam);
        assert!(night_brightened);
        assert_eq!(night_exp.lines, 20_000);
        assert!(
            night_exp.total(&cam) > ceiling.total(&cam) * 3.0,
            "brightened night should boost above ceiling-capped preview"
        );
        assert!(
            night_exp.digital < ceiling.digital,
            "longer optical exposure should keep digital gain lower than preview ceiling"
        );
        assert_eq!(night_plan[0].1, 12);
        assert!(
            night_plan.len() >= 4,
            "expected multi-stop short brackets for bright monitor, got {}",
            night_plan.len()
        );
        for pair in night_plan.windows(2) {
            assert!(pair[1].0.on_sensor(&cam) < pair[0].0.on_sensor(&cam));
        }

        // Pitch-dark flat room with no bright lights skips short brackets.
        let (flat_plan, _, flat_brightened) =
            burst_plan(ceiling, CaptureMode::Night, 0.08, 6.0, true, 20_000, &cam);
        assert!(flat_brightened);
        assert_eq!(flat_plan.len(), 1);
    }

    fn simulate_af(
        mut sweep: Sweep,
        mut focus: u32,
        score_at: impl Fn(u32) -> f32,
    ) -> (u32, usize) {
        let mut frames = 0usize;
        for _ in 0..200 {
            frames += 1;
            if sweep.wait > 0 {
                sweep.wait -= 1;
                continue;
            }
            let sc = if sweep.started { score_at(focus) } else { 0.0 };
            match sweep.advance(sc, focus) {
                AfAction::Move(pos, wait) => {
                    focus = pos;
                    sweep.wait = wait;
                }
                AfAction::Done(best) => return (best, frames),
            }
        }
        panic!("AF search did not converge within 200 frames");
    }

    #[test]
    fn smart_af_coarse_early_stop_and_parabolic_accuracy() {
        let lens = Lens {
            entity: String::new(),
            travel: 0..=4095,
            start: 2047,
        };
        // Narrow macro-like optical peak at 3420 (sigma = 160 DAC units).
        let peak = 3420.0f32;
        let optics = |pos: u32| -> f32 {
            let d = (pos as f32 - peak) / 160.0;
            5.0 + 95.0 * (-0.5 * d * d).exp()
        };
        let (found, frames) = simulate_af(Sweep::coarse(0.5, 0.5, 3600, &lens), 3600, optics);
        assert!(
            found.abs_diff(peak as u32) <= 35,
            "expected close to {peak}, got {found} in {frames} frames"
        );
        // Starting from the nearest rail (4095) with early stop should take far
        // fewer frames than a full-range 40-frame blind sweep.
        assert!(
            frames <= 30,
            "expected fast early-stopped coarse+fine, took {frames} frames"
        );
    }

    #[test]
    fn smart_af_hill_climb_converges_fast_and_falls_back_on_flat_blur() {
        let lens = Lens {
            entity: String::new(),
            travel: 0..=4095,
            start: 2047,
        };
        // Nearby peak: hill-climb from 1500 to 2380 without sweeping to 0 or 4095.
        let peak = 2380.0f32;
        let smooth_hill = |pos: u32| -> f32 {
            let d = (pos as f32 - peak) / 550.0;
            2.0 + 80.0 * (-0.5 * d * d).exp()
        };
        let (found, frames) =
            simulate_af(Sweep::hill_climb(0.5, 0.5, 1500, &lens), 1500, smooth_hill);
        assert!(
            found.abs_diff(peak as u32) <= 35,
            "hill-climb expected ~{peak}, got {found} in {frames} frames"
        );
        assert!(
            frames <= 26,
            "hill-climb should finish quickly, took {frames} frames"
        );

        // Far narrow peak where local slope at 500 is completely flat: must
        // escalate to coarse sweep and still lock onto the true peak at 3300.
        let far_peak = 3300.0f32;
        let flat_far = |pos: u32| -> f32 {
            let d = (pos as f32 - far_peak) / 140.0;
            4.0 + 90.0 * (-0.5 * d * d).exp()
        };
        let (found_far, _) = simulate_af(Sweep::hill_climb(0.5, 0.5, 500, &lens), 500, flat_far);
        assert!(
            found_far.abs_diff(far_peak as u32) <= 35,
            "flat-blur fallback expected ~{far_peak}, got {found_far}"
        );
    }
}
