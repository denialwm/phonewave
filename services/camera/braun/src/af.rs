// SPDX-License-Identifier: MIT
//! Contrast AF for the three pdx234 rear cameras. No images leave the frame buffer.
use crate::{camera::Camera, isp};
use std::ops::RangeInclusive;
use std::time::Instant;

fn sensor_point(x: f32, y: f32, rotation: u32, mirror: bool) -> (f32, f32) {
    let x = if mirror { 1. - x } else { x };
    match rotation {
        90 => (y, 1. - x),
        180 => (1. - x, 1. - y),
        270 => (1. - y, x),
        _ => (x, y),
    }
}

// Correlate adjacent, non-overlapping differences. Independent shot noise
// averages towards zero, unlike a sum of absolute or squared gradients.
// Measure edges at two scales, before preview resampling and tone mapping.
fn texture(g: &[f32], n: usize) -> f32 {
    let mut power = 0.;
    let mut light = 0.;
    for y in 0..n - 6 {
        for x in 0..n - 6 {
            let i = y * n + x;
            let a = g[i];
            for s in [1, n] {
                power += (g[i + 2 * s] - a) * (g[i + 3 * s] - g[i + s])
                    + 0.25 * (g[i + 4 * s] - a) * (g[i + 6 * s] - g[i + 2 * s]);
            }
            light += a;
        }
    }
    let count = ((n - 6) * (n - 6)) as f32;
    1000. * power.max(0.) / count / (light / count).max(12.).powi(2)
}

fn measure(cam: &Camera, data: &[u8], stride: usize, zoom: f32, point: (f32, f32)) -> f32 {
    let (w, h) = (cam.width as usize / 2, cam.height as usize / 2);
    if stride < w * 2 / 4 * 5 || data.len() < stride * 2 * h || w < 32 || h < 32 {
        return 0.;
    }
    let (sx, sy) = isp::cropped(w, h, zoom);
    let (x, y) = sensor_point(point.0, point.1, cam.rotation, cam.mirror);
    let n = (sx.min(sy) / 8).clamp(32, 192);
    let origin = |t: f32, len: usize, seen: usize| {
        let c = (len - seen) / 2 + (t.clamp(0., 1.) * seen as f32) as usize;
        c.saturating_sub(n / 2).min(len - n)
    };
    let (ox, oy) = (origin(x, w, sx), origin(y, h, sy));
    let [_, (gx, gy), (hx, hy), _] = cam.bayer.cell();
    let mut grid = Vec::with_capacity(n * n);
    for j in oy..oy + n {
        let a = &data[(2 * j + gy) * stride..];
        let b = &data[(2 * j + hy) * stride..];
        for i in ox..ox + n {
            let v = 0.5 * (cam.sample(a, 2 * i + gx) + cam.sample(b, 2 * i + hx));
            grid.push((v - cam.black).max(0.));
        }
    }
    if cam.id == "imx650" {
        tele_texture(&grid, n)
    } else {
        texture(&grid, n)
    }
}

fn around(center: u32, r: &RangeInclusive<u32>, step: u32, radius: u32) -> Vec<u32> {
    let lo = center.saturating_sub(radius).max(*r.start());
    let hi = (center + radius).min(*r.end());
    let mut p = vec![lo, hi, center];
    for k in 1..=radius / step {
        p.extend([
            center.saturating_sub(step * k).max(lo),
            (center + step * k).min(hi),
        ]);
    }
    p.sort_unstable();
    p.dedup();
    p
}

fn peak(samples: &[(u32, f32)], prior: u32, fit: bool) -> (u32, f32) {
    let i = (0..samples.len())
        .max_by(|&i, &j| {
            samples[i].1.total_cmp(&samples[j].1).then_with(|| {
                samples[j]
                    .0
                    .abs_diff(prior)
                    .cmp(&samples[i].0.abs_diff(prior))
            })
        })
        .unwrap();
    let (p, m) = samples[i];
    if fit && i > 0 && i + 1 < samples.len() {
        let (a, l) = samples[i - 1];
        let (b, r) = samples[i + 1];
        let curvature = 2. * m - l - r;
        if p - a == b - p && curvature > 0.001 * m {
            let off = (0.5 * (r - l) / curvature).clamp(-0.5, 0.5);
            return ((p as f32 + (b - p) as f32 * off).round() as u32, m);
        }
    }
    (p, m)
}

// Start at the last confirmed point. Stop only with a strong peak
// bounded on both sides. If in doubt, cover the original range.
fn search_order(travel: &RangeInclusive<u32>, prior: u32) -> Vec<u32> {
    let mut points = around(prior, travel, 64, travel.end() - travel.start());
    points.sort_by_key(|p| p.abs_diff(prior));
    points
}

fn bracketed(samples: &[(u32, f32)], prior: u32, travel: &RangeInclusive<u32>) -> bool {
    if samples.len() < 3 {
        return false;
    }
    let (p, m) = peak(samples, prior, false);
    if m < 1. {
        return false;
    }
    let a = p.saturating_sub(64).max(*travel.start());
    let b = (p + 64).min(*travel.end());
    let down = |x| samples.iter().any(|&(q, v)| q == x && v < m * 0.92);
    // Do not stop early on a travel end or a truncated interval.
    p - a == 64 && b - p == 64 && down(a) && down(b)
}

#[derive(PartialEq, Debug, Clone, Copy)]
enum Phase {
    LocalZoom,
    ZoomProbe,
    Edge,
    Coarse,
    Fine,
    Micro,
    Check,
    Retry,
}

#[derive(Default)]
struct CaptureClock {
    last: Option<u32>,
    travel: u32,
    prev: Option<u32>,
    scored: u32,
    gaps: u32,
    commands: u32,
}

impl CaptureClock {
    // CAMSS buffer completion numbers wrap. They are not exposure SOFs.
    fn advance(&mut self, seq: u32) -> bool {
        if let Some(last) = self.last {
            let delta = seq.wrapping_sub(last);
            if delta == 0 || delta > i32::MAX as u32 {
                return false;
            }
            self.gaps = self.gaps.saturating_add(delta - 1);
        }
        self.last = Some(seq);
        true
    }
}

pub(super) struct Scan {
    clock: CaptureClock,
    point: (f32, f32),
    travel: RangeInclusive<u32>,
    prior: u32,
    phase: Phase,
    positions: Vec<u32>,
    scores: Vec<(u32, f32)>,
    frames: Vec<f32>,
    skip: u8,
    next: Option<u32>,
    done: bool,
    peak: f32,
    started: Instant,
    waiting: Option<Instant>,
    first_ms: Option<u128>,
    head: usize,
    flat_full: bool,
    probing: bool,
    local: bool,
    local_score: f32,
    guards: [(u32, f32); 3],
    center: u32,
}
impl Scan {
    pub fn new(point: (f32, f32), travel: RangeInclusive<u32>, prior: u32) -> Self {
        let prior = prior.clamp(*travel.start(), *travel.end());
        let mut scan = Self {
            point,
            travel,
            prior,
            phase: Phase::Coarse,
            positions: vec![],
            scores: vec![],
            frames: vec![],
            skip: 0,
            next: None,
            done: false,
            peak: 0.,
            started: Instant::now(),
            waiting: None,
            first_ms: None,
            clock: CaptureClock::default(),
            head: 3,
            flat_full: false,
            probing: false,
            local: false,
            local_score: 0.,
            guards: [(0, 0.); 3],
            center: prior,
        };
        scan.begin(Phase::Coarse, search_order(&scan.travel, prior));
        scan
    }
    fn begin(&mut self, phase: Phase, mut positions: Vec<u32>) {
        if self.travel == (15..=767)
            && positions.last().is_some_and(|&q| q <= 255)
            && matches!(phase, Phase::Fine | Phase::Micro)
            && let Some(last) = self.clock.prev
            && last.abs_diff(positions[0]) > last.abs_diff(*positions.last().unwrap())
        {
            // peak() always receives positions sorted by code, not time.
            positions.reverse();
        }
        self.phase = phase;
        self.scores.clear();
        self.next = Some(positions[0]);
        self.positions = positions;
    }
    // For a settled tap, first take the two actual edge fine samples
    // plus a wider shoulder. Reuse them only if both slopes are clear.
    // Below the lower calibration line the descending legs are short.
    // Visit the outward shoulders first, then sample on the way back
    // instead of traversing the slow region twice. Keep every fallback.
    fn approach_low(&mut self, fallback: bool) {
        if self.travel != (15..=767) || self.prior > 143 {
            return;
        }
        // A failed edge probe introduces a half-step. Its measured peak
        // may need a fourth outer sample to span three full intervals.
        // Farther inside, two outer neighbors already cover that side.
        let limit = self.prior
            + match self.prior {
                15..=31 if fallback => 256,
                15..=79 => 192,
                _ => 128,
            };
        self.positions
            .sort_by_key(|&p| (p > limit, if p <= limit { limit - p } else { p }));
        self.head = self.positions.partition_point(|&p| p <= limit);
        self.next = Some(self.positions[0]);
    }

    pub fn tapped(mut self) -> Self {
        let (lo, hi) = (*self.travel.start(), *self.travel.end());
        if hi - lo >= 256 && self.prior - lo <= 16 {
            self.begin(Phase::Edge, vec![lo + 48, lo + 16, lo]);
        } else if hi - lo >= 256 && hi - self.prior <= 16 {
            self.begin(Phase::Edge, vec![hi - 48, hi - 16, hi]);
        } else {
            self.approach_low(false);
        }
        self
    }
    fn tap_fallback(&mut self) {
        let (lo, hi) = (*self.travel.start(), *self.travel.end());
        if hi - lo < 256 || (self.prior - lo > 16 && hi - self.prior > 16) {
            return;
        }
        let mid = if self.prior - lo <= 16 {
            self.prior + 32
        } else {
            self.prior - 32
        };
        let edge = if self.prior - lo <= 16 { lo } else { hi };
        self.head = if edge == self.prior { 3 } else { 4 };
        self.positions.insert(1, mid);
        self.positions[..self.head].sort_by_key(|x| x.abs_diff(512));
        self.next = Some(self.positions[0]);
    }
    // On this module, the long end gives a stronger close-focus slope.
    // Probe only after the zoom has settled. The edge test still requires
    // three fresh 5-frame medians, micro focus and a final stationary check.
    pub fn after_zoom(self, confirmed: bool, goal: i32) -> Self {
        if confirmed && self.travel == (15..=767) && self.prior <= 31 && goal >= 1393 {
            self.tapped()
        } else {
            self.parked()
        }
    }

    // A trusted center is valid for just one zoom, within this stream.
    pub fn center_seed(&self, code: u32) -> bool {
        self.confirmed(code)
            && !self.local
            && !self.probing
            && self.point == (0.5, 0.5)
            && self.travel == (15..=767)
            && (319..=703).contains(&code)
    }

    pub fn follow_center(
        mut self,
        confirmed: bool,
        goal: i32,
        flat: Option<Instant>,
        crop: f32,
        seed: Option<Instant>,
    ) -> Self {
        if confirmed
            && self.travel == (15..=767)
            && self.point == (0.5, 0.5)
            && (319..=703).contains(&self.prior)
            && (1022..=1450).contains(&goal)
            && crop == 1.
            && flat.is_none()
            && seed.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(5))
        {
            // Keep the old coarse order and stop rules, even for a new subject.
            self.local = true;
            return self.parked();
        }
        self.zoom_follow(confirmed, goal, flat, crop)
    }

    fn local_peak(&self) -> Option<(u32, f32)> {
        let mut points = self.guards.to_vec();
        points.extend_from_slice(&self.scores);
        points.sort_by_key(|q| q.0);
        let s = &points;
        if s.len() != 5 || s.iter().any(|&(_, x)| !x.is_finite() || x <= 0.) {
            return None;
        }
        let m = s[2].1;
        if m < 1.
            || !bracketed(s, self.prior, &self.travel)
            || s[0].1 >= s[1].1
            || s[4].1 >= s[3].1
            || s[1].1 >= 0.99 * m
            || s[3].1 >= 0.99 * m
        {
            return None;
        }
        let (at, _) = peak(&s[1..4], self.prior, true);
        (at.abs_diff(self.prior) <= 4).then_some((at, m))
    }

    fn abandon_local(&mut self) {
        self.local = false;
        self.guards = [(0, 0.); 3];
        self.local_score = 0.;
        self.center = self.prior;
        self.resume_full();
    }

    pub fn cancel_local(&mut self) {
        if self.local {
            self.frames.clear();
            self.abandon_local();
        }
    }

    pub fn flat_center(&self) -> bool {
        self.done
            && self.flat_full
            && self.phase == Phase::Check
            && self.point == (0.5, 0.5)
            && self.prior == 391
            && self.scores.len() == 1
            && self.scores[0].0 == self.prior
            && (0.0..0.04).contains(&self.scores[0].1)
    }

    pub fn zoom_follow(
        mut self,
        confirmed: bool,
        goal: i32,
        flat: Option<Instant>,
        crop: f32,
    ) -> Self {
        if !confirmed
            && self.travel == (15..=767)
            && self.prior == 391
            && self.point == (0.5, 0.5)
            && crop == 1.
            && (1022..=1450).contains(&goal)
            && flat.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(8))
        {
            // First stop at the existing zoom reference, then check
            // both sides and remeasure the prior. No seed on this path.
            self.probing = true;
            self.begin(Phase::ZoomProbe, vec![255, 135, 647, 767]);
            return self;
        }
        self.after_zoom(confirmed, goal)
    }

    fn resume_full(&mut self) {
        self.probing = false;
        self.flat_full = false;
        self.peak = 0.;
        self.begin(Phase::Coarse, search_order(&self.travel, self.prior));
        self.head = from_park(&mut self.positions, self.prior, &self.travel);
        self.next = Some(self.positions[0]);
    }

    pub fn parked(mut self) -> Self {
        self.head = from_park(&mut self.positions, self.prior, &self.travel);
        self.approach_low(false);
        self.next = Some(self.positions[0]);
        self
    }
    // A new ROI has no bearing on a pending, unmeasured move. Preserve
    // the park plan and the original timer. Once sampling begins, a new
    // tap must discard the old ROI's evidence and start a fresh scan.
    pub fn retarget_unmeasured(&mut self, point: (f32, f32)) -> bool {
        if self.phase != Phase::Coarse
            || self.first_ms.is_some()
            || !self.frames.is_empty()
            || !self.scores.is_empty()
            || self.done
        {
            return false;
        }
        self.point = point;
        true
    }
    pub fn command(&mut self) -> Option<u32> {
        let p = self.next.take()?;
        self.clock.commands += 1;
        if let Some(last) = self.clock.prev.replace(p) {
            self.clock.travel += last.abs_diff(p);
        }
        self.waiting = Some(Instant::now());
        self.skip = 2;
        Some(p)
    }
    // A flat search or a failed check followed by retry has no reliable
    // Micro peak. Neither should influence the next session.
    pub fn confirmed(&self, code: u32) -> bool {
        self.done
            && self.phase == Phase::Check
            && self.peak.is_finite()
            && self.peak >= 1.0
            && self.scores.len() == 1
            && self.scores[0].0 == code
            && (0.94..=1.10).contains(&(self.scores[0].1 / self.peak))
    }

    pub fn done(&self) -> bool {
        self.done
    }
    pub fn capture(&mut self, cam: &Camera, f: &crate::device::Frame<'_>, zoom: f32) {
        if !self.clock.advance(f.sequence) || self.next.is_some() || self.done {
            return;
        }
        if self.skip == 0 {
            self.clock.scored += 1;
        }
        self.frame(cam, f.data, f.stride, zoom);
    }

    pub fn frame(&mut self, cam: &Camera, raw: &[u8], stride: usize, zoom: f32) {
        if self.next.is_some() || self.done {
            return;
        }
        if self.waiting.take().is_some() {
            self.first_ms
                .get_or_insert(self.started.elapsed().as_millis());
        }
        if self.skip > 0 {
            self.skip -= 1;
            return;
        }
        let mut score = measure(cam, raw, stride, zoom, self.point);
        if cam.id == "imx650" {
            let (x, y) = self.point;
            let sample = |dx: f32, dy: f32| {
                measure(
                    cam,
                    raw,
                    stride,
                    zoom,
                    ((x + dx).clamp(0., 1.), (y + dy).clamp(0., 1.)),
                )
            };
            score = 0.5 * score
                + 0.125
                    * (sample(-0.085, 0.)
                        + sample(0.085, 0.)
                        + sample(0., -0.085)
                        + sample(0., 0.085));
        }
        self.score(&cam.id, score);
    }
    fn score(&mut self, id: &str, score: f32) {
        self.frames.push(score);
        // A stable pair already agrees. Keep the third sample for noisy
        // micro measurements, retries and the final stationary check.
        let stable = self.frames.len() == 2
            && (self.frames[0] - self.frames[1]).abs() <= self.frames[0] * 0.015;
        let count = match self.phase {
            Phase::Edge | Phase::ZoomProbe | Phase::LocalZoom => 5,
            Phase::Micro if stable && id != "imx650" => 2,
            Phase::Fine | Phase::Micro | Phase::Check | Phase::Retry if id == "imx650" => 5,
            Phase::Coarse if id == "imx650" => {
                let p = self.positions[self.scores.len()];
                if !(self.local && p == self.prior)
                    && p != *self.travel.start()
                    && p != *self.travel.end()
                    && quiet_triplet(&self.frames)
                {
                    3
                } else {
                    5
                }
            }
            Phase::Coarse => 1,
            Phase::Fine => 2,
            _ => 3,
        };
        if self.frames.len() < count {
            return;
        }
        self.frames.sort_by(f32::total_cmp);
        let value = (self.frames[(count - 1) / 2] + self.frames[count / 2]) * 0.5;
        self.frames.clear();
        let p = self.positions[self.scores.len()];
        self.scores.push((p, value));
        if self.local
            && (!value.is_finite()
                || value < 0.
                || (self.phase == Phase::Check && !(0.94..=1.10).contains(&(value / self.peak))))
        {
            self.abandon_local();
            return;
        }
        if self.probing && !(0.0..0.04).contains(&value) {
            // A single new textured median cancels this shortcut.
            self.resume_full();
            return;
        }
        if self.phase == Phase::Coarse && self.scores.len() == self.head {
            // Probe the more promising side in order, without repeatedly
            // driving back and forth over the same part of the travel.
            let (peak_pos, _) = peak(&self.scores, self.prior, false);
            let prior = self.prior;
            if id == "imx650" && peak_pos == prior && self.head == 3 {
                // With no preferred side, keep going in the direction of
                // the third probe. Do not alternate between distant ends.
                let high = p > prior;
                self.positions[self.head..]
                    .sort_by_key(|&q| ((q > prior) != high, q.abs_diff(prior)));
            } else if peak_pos != prior {
                self.positions[self.head..]
                    .sort_by_key(|&q| ((q > prior) != (peak_pos > prior), q.abs_diff(prior)));
            }
        }
        if let Some(&next) = self.positions.get(self.scores.len()) {
            let shoulder = id == "imx650"
                && self.phase == Phase::Coarse
                && zoom_shoulder(&self.scores, self.prior, &self.travel);
            let plateau = !shoulder
                && id == "imx650"
                && self.phase == Phase::Coarse
                && tele_plateau(&self.scores, self.prior, &self.travel);
            let early = id == "imx650"
                && self.phase == Phase::Coarse
                && (decisive_edge(&self.scores, self.prior, &self.travel)
                    || edge_recheck(&self.scores, self.prior, &self.travel)
                    || sustained_edge(&self.scores, self.prior, &self.travel)
                    || (self.scores.len() == self.head
                        && tap_edge(&self.scores, self.prior, &self.travel)));
            if self.phase != Phase::Coarse
                || (!plateau
                    && !shoulder
                    && !early
                    && !bracketed(&self.scores, self.prior, &self.travel))
            {
                self.next = Some(next);
                return;
            }
        }
        self.scores.sort_by_key(|v| v.0);
        let (best, max) = peak(
            &self.scores,
            self.prior,
            matches!(self.phase, Phase::Fine | Phase::Micro),
        );
        let min = self.scores.iter().map(|s| s.1).fold(max, f32::min);
        if self.phase == Phase::Coarse && self.local {
            if self.scores.len() == 3
                && best == self.prior
                && bracketed(&self.scores, self.prior, &self.travel)
            {
                // Reuse only the five-frame center measured after zoom.
                // Both fine shoulders, Micro and the stationary check stay fresh.
                self.guards.copy_from_slice(&self.scores);
                let mut pair = vec![best - 16, best + 16];
                if self.clock.prev.is_some_and(|p| p > best) {
                    pair.reverse();
                }
                self.begin(Phase::LocalZoom, pair);
                return;
            }
            self.local = false;
        }
        if matches!(self.phase, Phase::Micro | Phase::Fine) && self.scores.len() > 1 {
            // If the predicted peak lies at an edge, extend in that direction.
            let first = self.scores[0].0;
            let last = self.scores.last().unwrap().0;
            let (step, radius) = if self.phase == Phase::Fine {
                (16, 48)
            } else {
                (2, 8)
            };
            let left = first.saturating_sub(step).max(*self.travel.start());
            let right = (last + step).min(*self.travel.end());
            let extend = if best == first && left < first {
                Some(left)
            } else if best == last && right > last {
                Some(right)
            } else {
                None
            };
            if let Some(pos) = extend
                && pos.abs_diff(self.center) <= radius
            {
                self.positions.push(pos);
                self.next = Some(pos);
                return;
            }
        }
        match self.phase {
            Phase::LocalZoom => {
                if let Some((at, score)) = self.local_peak() {
                    self.center = at;
                    self.local_score = score;
                    self.begin(Phase::Micro, around(at, &self.travel, 2, 2));
                } else {
                    self.local = false;
                    // These two fresh five-frame shoulders already belong
                    // to the normal Fine grid. Reacquire its center last.
                    self.phase = Phase::Fine;
                    self.center = self.prior;
                    self.positions.push(self.prior);
                    self.next = Some(self.prior);
                }
            }
            Phase::ZoomProbe => {
                self.peak = 0.;
                self.begin(Phase::Check, vec![self.prior]);
            }
            Phase::Edge => {
                let at = self.positions[2];
                if best == at && edge_fine(&self.scores, at) {
                    self.center = at;
                    self.begin(Phase::Micro, around(at, &self.travel, 2, 2));
                } else {
                    // Retain the original timer. Do not mix the probe
                    // with new scores, especially if the scene moved.
                    self.begin(Phase::Coarse, search_order(&self.travel, self.prior));
                    self.tap_fallback();
                    self.approach_low(true);
                }
            }
            // In a textureless tele frame the winning code can be a
            // different noise spike on every pass. Keep the prior after
            // covering the full range, and check it with five fresh frames.
            Phase::Coarse
                if id == "imx650" && max < 0.05 && self.scores.len() == self.positions.len() =>
            {
                self.flat_full = self.scores.iter().all(|&(_, v)| (0.0..0.04).contains(&v));
                self.peak = 0.;
                self.begin(Phase::Check, vec![self.prior]);
            }
            Phase::Coarse if max < 0.02 || min > max * 0.97 => {
                self.begin(Phase::Check, vec![self.prior])
            }
            Phase::Coarse => {
                self.center = best;
                self.begin(Phase::Fine, around(best, &self.travel, 16, 16));
            }
            Phase::Fine => {
                self.center = best;
                self.begin(Phase::Micro, around(best, &self.travel, 2, 2));
            }
            Phase::Micro
                if self.local
                    && (best == self.scores[0].0
                        || best == self.scores.last().unwrap().0
                        || !(0.94..=1.15).contains(&(max / self.local_score))
                        || max < 1.) =>
            {
                self.abandon_local()
            }
            Phase::Micro => {
                self.peak = max;
                self.begin(Phase::Check, vec![best]);
            }
            Phase::Check if max < 0.88 * self.peak => {
                self.begin(Phase::Retry, around(best, &self.travel, 4, 8))
            }
            Phase::Retry => {
                self.peak = 0.;
                self.begin(Phase::Check, vec![best]);
            }
            Phase::Check => {
                self.done = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn covers_edges_and_preserves_center() {
        for p in 256..=768 {
            let v = around(p, &(256..=768), 2, 8);
            assert!(v.contains(&p));
            assert!(v.iter().all(|i| (256..=768).contains(i)));
            assert!(v.windows(2).all(|w| w[0] < w[1]));
            let mut order = search_order(&(256..=768), p);
            assert_eq!(order[0], p);
            order.sort_unstable();
            assert_eq!(order.first(), Some(&256));
            assert_eq!(order.last(), Some(&768));
            assert!(order.windows(2).all(|s| (1..=64).contains(&(s[1] - s[0]))));
        }
    }
    #[test]
    fn tracks_every_position_to_one_code() {
        for optimal in 256..=768 {
            let mut scan = Scan::new((0.5, 0.5), 256..=768, 512);
            let mut at = 0;
            for _ in 0..110 {
                if let Some(p) = scan.command() {
                    at = p;
                }
                let defocus = (at as f32 - optimal as f32) / 20.;
                scan.score("test", 100. / (1. + defocus * defocus));
                if scan.done() {
                    break;
                }
            }
            assert!(
                scan.done() && at.abs_diff(optimal) <= 1,
                "{optimal} ended at {at}"
            );
        }
    }
    #[test]
    fn blank_scene_keeps_position() {
        let mut scan = Scan::new((0.5, 0.5), 256..=768, 487);
        let mut at = 0;
        for _ in 0..32 {
            if let Some(p) = scan.command() {
                at = p;
            }
            scan.score("test", 0.);
            if scan.done() {
                break;
            }
        }
        assert!(scan.done() && at == 487);
    }
    #[test]
    fn recovery_is_bounded() {
        let mut scan = Scan::new((0.5, 0.5), 256..=768, 512);
        let mut retries = 0;
        for _ in 0..100 {
            if scan.command().is_some() && scan.phase == Phase::Retry {
                retries += 1;
            }
            scan.score(
                "test",
                match scan.phase {
                    Phase::Check => 0.,
                    Phase::Coarse => scan.scores.len() as f32,
                    _ => 10.,
                },
            );
            if scan.done() {
                break;
            }
        }
        assert!(scan.done() && (1..=5).contains(&retries));
    }
    #[test]
    fn raw_edges_and_exposure() {
        let grid = |blur: f32, gain: f32| -> Vec<f32> {
            (0..128 * 128)
                .map(|i| {
                    let x = (i % 128) as f32;
                    gain * (100. + 80. * ((x - 64.) / blur).tanh())
                })
                .collect()
        };
        let score = texture(&grid(1., 1.), 128);
        assert!(score > texture(&grid(8., 1.), 128));
        assert!((score - texture(&grid(1., 2.), 128)).abs() < 0.001);
    }
    #[test]
    fn rotation_matches_denial() {
        assert_eq!(sensor_point(0.25, 0.75, 90, false), (0.75, 0.75));
        assert_eq!(sensor_point(0.25, 0.75, 270, false), (0.25, 0.25));
        assert_eq!(sensor_point(0.25, 0.75, 270, true), (0.25, 0.75));
    }
}

#[cfg(test)]
mod timing {
    use super::*;
    fn run(prior: u32, target: u32, width: f32) -> (u32, usize) {
        let mut scan = Scan::new((0.5, 0.5), 256..=768, prior);
        let mut p = prior;
        let mut frames = 0;
        while !scan.done() {
            if let Some(pos) = scan.command() {
                p = pos;
                assert_eq!(scan.skip, 2);
                assert!((256..=768).contains(&p));
            }
            frames += 1;
            assert!(frames <= 150);
            if scan.skip > 0 {
                scan.skip -= 1;
                continue;
            }
            let x = (target as f32 - p as f32) / width;
            scan.score("sim", 100. / (1. + x * x));
        }
        (p, frames)
    }
    #[test]
    fn verify_centers_and_limits() {
        for prior in [256, 257, 276, 316, 487, 512, 681, 767, 768] {
            for width in [10., 25., 60.] {
                for target in 256..=768 {
                    let (p, frames) = run(prior, target, width);
                    assert!(
                        p.abs_diff(target) <= 1,
                        "target {target} from {prior}, width {width}: {p}"
                    );
                    assert!(frames < 120);
                }
            }
        }
    }
    #[test]
    fn close_tap_is_faster() {
        for target in 504..=520 {
            let (_, frames) = run(512, target, 24.);
            assert!(frames <= 65, "{target} took {frames} frames");
        }
    }
    #[test]
    fn require_both_shoulders() {
        let r = 256..=768;
        assert!(!bracketed(&[(512, 50.), (448, 10.), (576, 49.)], 512, &r));
        assert!(!bracketed(&[(512, 0.9), (448, 0.3), (576, 0.3)], 512, &r));
        assert!(bracketed(&[(512, 50.), (448, 8.), (576, 10.)], 512, &r));
    }
}

// A fixed long lens with a subject nearer than its closest supported
// position otherwise crosses the whole range twice. Only skip the unused
// side if the sampled direction keeps improving right to the limit.
fn decisive_edge(samples: &[(u32, f32)], prior: u32, travel: &RangeInclusive<u32>) -> bool {
    let Some(&(p, m)) = samples.last() else {
        return false;
    };
    if samples.len() < 6
        || !m.is_finite()
        || m < 1.
        || p == prior
        || (p != *travel.start() && p != *travel.end())
        || samples.iter().any(|&(_, v)| !v.is_finite() || v <= 0.)
    {
        return false;
    }
    let mut path: Vec<_> = samples
        .iter()
        .copied()
        .filter(|&(q, _)| q == prior || (q > prior) == (p > prior))
        .collect();
    path.sort_by_key(|&(q, _)| q.abs_diff(prior));
    if path.len() < 5 || path[0].0 != prior || m < path[0].1 * 1.55 {
        return false;
    }
    let opposite = samples
        .iter()
        .filter(|&&(q, _)| q != prior && (q > prior) != (p > prior))
        .map(|&(_, v)| v)
        .fold(0.0f32, f32::max);
    opposite > 0.
        && opposite < 0.65 * m
        && path.windows(2).all(|w| w[1].1 > w[0].1 * 1.035)
        && m > path[path.len() - 2].1 * 1.075
}
#[test]
fn edge_needs_consistent_rise() {
    let r = 272..=752;
    let mut samples = [
        (512, 1.2),
        (448, 1.45),
        (576, 1.1),
        (384, 1.85),
        (320, 2.12),
        (272, 2.7),
    ];
    assert!(decisive_edge(&samples, 512, &r));
    let mirror = samples.map(|(p, s)| (1024 - p, s));
    assert!(decisive_edge(&mirror, 512, &r));
    assert!(!decisive_edge(&samples[..5], 512, &r));
    for (i, v) in [
        (1, 1.1),
        (2, 2.),
        (3, 2.3),
        (4, 2.65),
        (5, 0.8),
        (0, f32::NAN),
    ] {
        let old = samples[i].1;
        samples[i].1 = v;
        assert!(!decisive_edge(&samples, 512, &r));
        samples[i].1 = old;
    }
}

// Keep detail down to the native green grid, but include broader edges
// which survive the tele lens's initial defocus. Pool before differencing.
fn tele_texture(g: &[f32], n: usize) -> f32 {
    let pool = |data: &[f32], stride: usize| {
        let m = stride / 2;
        let mut dst = Vec::with_capacity(m * m);
        for y in 0..m {
            for x in 0..m {
                let a = 2 * (y * stride + x);
                dst.push(0.25 * (data[a] + data[a + 1] + data[a + stride] + data[a + stride + 1]));
            }
        }
        dst
    };
    let half = pool(g, n);
    let quarter = pool(&half, n / 2);
    0.25 * texture(g, n) + 0.50 * texture(&half, n / 2) + 0.25 * texture(&quarter, n / 4)
}

#[test]
fn tele_texture_tracks_blur_and_exposure() {
    for n in [32, 47, 189, 192] {
        let measure = |blur: f32, gain: f32| {
            let g = (0..n * n)
                .map(|i| {
                    let x = (i % n) as f32 - n as f32 / 2.;
                    gain * (128. + 110. * (x / blur).tanh())
                })
                .collect::<Vec<_>>();
            tele_texture(&g, n)
        };
        let sharp = measure(0.7, 1.);
        assert!(sharp > measure(5., 1.));
        assert!((sharp - measure(0.7, 2.)).abs() < 0.001);
        assert_eq!(tele_texture(&vec![20.; n * n], n), 0.);
    }
}
// On a repeated tap close to a travel limit, the samples can only bracket
// the last lock on one side. Require the true end, prior and two successively
// weaker interior measurements. Still perform fine, micro, and lock checks.
fn edge_recheck(samples: &[(u32, f32)], prior: u32, r: &RangeInclusive<u32>) -> bool {
    let (lo, hi) = (*r.start(), *r.end());
    if hi - lo < 256 || samples.len() < 3 || samples.len() > 4 {
        return false;
    }
    let (edge, a, b) = if prior - lo <= 16 {
        (lo, prior + 64, prior + 128)
    } else if hi - prior <= 16 {
        (hi, prior - 64, prior - 128)
    } else {
        return false;
    };
    let at = |p: u32| samples.iter().find(|v| v.0 == p).map(|v| v.1);
    let (Some(e), Some(start), Some(near), Some(far)) = (at(edge), at(prior), at(a), at(b)) else {
        return false;
    };
    // With the true endpoint as the seed, the parked plan has an
    // additional observation. A reversal there vetoes an early exit.
    if prior == edge && samples.len() == 4 {
        let third = if edge == lo { prior + 192 } else { prior - 192 };
        if !at(third).is_some_and(|v| v.is_finite() && v > 0. && v < far) {
            return false;
        }
    }
    [e, start, near, far]
        .iter()
        .all(|v| v.is_finite() && *v > 0.)
        && e.min(start) >= 2.
        && e.min(start) >= 0.88 * e.max(start)
        && near < 0.80 * e.min(start)
        && far < 0.86 * near
}
#[test]
fn edge_repeat_rejects_weak_flat_or_reversing_evidence() {
    let r = 15..=767;
    let s = [(18, 16.74), (15, 17.19), (82, 11.59), (146, 8.4)];
    assert!(edge_recheck(&s, 18, &r));
    assert!(edge_recheck(&s.map(|(x, y)| (782 - x, y)), 764, &r));
    assert!(!edge_recheck(&s[..3], 18, &r));
    for (i, v) in [(0, 0.), (1, 1.), (2, 16.), (3, 12.), (1, f32::NAN)] {
        let mut t = s;
        t[i].1 = v;
        assert!(!edge_recheck(&t, 18, &r));
    }
}
// Begin from the 512 park position only when starting a stream or
// changing focal length. A normal tap starts at the last known lock.
fn from_park(order: &mut [u32], prior: u32, travel: &RangeInclusive<u32>) -> usize {
    if order.len() < 5 || travel.end() - travel.start() < 256 {
        return 3;
    }
    let (lo, hi) = (*travel.start(), *travel.end());
    let near = prior - lo <= 32;
    let far = hi - prior <= 32;
    let probes = if near || far {
        let edge = if near { lo } else { hi };
        if edge == prior { 4 } else { 5 }
    } else {
        3
    };
    // Read the third shoulder on the way to the edge. This avoids a
    // 192-code round trip if the first two shoulders were marginal.
    // Both park codes are inside the sampled edges on this module.
    order[..probes].sort_by_key(|x| x.abs_diff(512));
    probes
}

fn quiet_triplet(s: &[f32]) -> bool {
    if s.len() != 3 || !s.iter().all(|x| x.is_finite() && *x > 1.) {
        return false;
    }
    let (lo, hi) = s
        .iter()
        .fold((f32::MAX, 0.0_f32), |(l, h), &v| (l.min(v), h.max(v)));
    hi <= 1.035 * lo
}

#[test]
fn park_plan_keeps_every_fallback() {
    let r = 15..=767;
    for p in r.clone() {
        let mut plan = search_order(&r, p);
        let mut old = plan.clone();
        from_park(&mut plan, p, &r);
        if p == 391 {
            assert_eq!(&plan[..3], &[455, 391, 327]);
        }
        if p == 18 {
            assert_eq!(&plan[..5], &[210, 146, 82, 18, 15]);
        }
        if p == 767 {
            assert_eq!(&plan[..4], &[575, 639, 703, 767]);
        }
        old.sort_unstable();
        plan.sort_unstable();
        assert_eq!(plan, old);
    }
    assert!(quiet_triplet(&[4., 4.1, 4.05]));
    for a in [[3., 3., 4.], [0., 0., 0.], [4., f32::NAN, 4.], [1., 1., 1.]] {
        assert!(!quiet_triplet(&a));
    }
}

#[test]
fn tap_preserves_inflight_plan_only_before_sampling() {
    let mut scan = Scan::new((0.5, 0.5), 15..=767, 18).parked();
    let before = scan.started;
    assert!(scan.retarget_unmeasured((0.2, 0.5)));
    assert_eq!(scan.command(), Some(210));
    assert!(scan.retarget_unmeasured((0.8, 0.1)));
    assert_eq!(scan.point, (0.8, 0.1));
    assert_eq!(scan.started, before);
    assert_eq!(scan.command(), None);
    assert_eq!(scan.skip, 2);
    scan.first_ms = Some(17);
    assert!(!scan.retarget_unmeasured((0.1, 0.1)));
    scan.first_ms = None;
    scan.frames.push(4.0);
    assert!(!scan.retarget_unmeasured((0.1, 0.1)));
    assert_eq!(scan.point, (0.8, 0.1));
}

#[test]
fn only_stable_final_checks_can_seed() {
    let mut scan = Scan::new((0.5, 0.5), 15..=767, 391);
    scan.phase = Phase::Check;
    scan.scores.push((17, 5.));
    scan.peak = 5.;
    assert!(!scan.confirmed(17));
    scan.done = true;
    assert!(scan.confirmed(17));
    assert!(!scan.confirmed(19));
    for peak in [0., 0.4, 3., 5.8, f32::NAN, f32::INFINITY] {
        scan.peak = peak;
        assert!(!scan.confirmed(17));
    }
}

// A marginal shoulder is not enough to trust the edge. The next point
// in the original plan gives a third independent interval. Only finish
// coarse search when the decline persists over all three intervals.
fn sustained_edge(samples: &[(u32, f32)], prior: u32, travel: &RangeInclusive<u32>) -> bool {
    let (lo, hi) = (*travel.start(), *travel.end());
    if hi - lo < 256 || !travel.contains(&prior) {
        return false;
    }
    let low = prior - lo <= 32;
    if !low && hi - prior > 32 {
        return false;
    }
    let edge = if low { lo } else { hi };
    if samples.len() != if prior == edge { 4 } else { 5 } {
        return false;
    }
    let at = |q| samples.iter().find(|s| s.0 == q).map(|s| s.1);
    let inside = |d| at(if low { prior + d } else { prior - d });
    let (Some(end), Some(seed), Some(a), Some(b), Some(c)) =
        (at(edge), at(prior), inside(64), inside(128), inside(192))
    else {
        return false;
    };
    let floor = end.min(seed);
    [end, seed, a, b, c]
        .iter()
        .all(|v| v.is_finite() && *v > 0.)
        && floor >= 2.
        && floor >= 0.85 * end.max(seed)
        && a < 0.92 * floor
        && b < 0.92 * a
        && c < 0.93 * b
        && c < 0.65 * floor
}

#[test]
fn sustained_edge_requires_three_independent_intervals() {
    let r = 15..=767;
    let s = [
        (144, 12.01194),
        (80, 14.95985),
        (16, 18.62302),
        (15, 18.77542),
        (208, 10.51149),
    ];
    assert!(!edge_recheck(&s[..4], 16, &r));
    assert!(!sustained_edge(&s[..4], 16, &r));
    assert!(sustained_edge(&s, 16, &r));
    assert!(sustained_edge(&s.map(|(p, v)| (782 - p, v)), 766, &r));
    assert!(sustained_edge(
        &[(143, 12.), (79, 15.), (15, 18.), (207, 10.)],
        15,
        &r
    ));
    for (i, v) in [
        (0, 14.5),
        (1, 18.),
        (2, 14.),
        (3, 0.),
        (4, 11.9),
        (4, f32::NAN),
        (2, f32::INFINITY),
    ] {
        let mut noisy = s;
        noisy[i].1 = v;
        assert!(!sustained_edge(&noisy, 16, &r));
    }
    let mut missing = s;
    missing[4].0 = 209;
    assert!(!sustained_edge(&missing, 16, &r));
}

#[test]
fn coarse_replay_retains_full_fallback() {
    for reverse in [false, true] {
        let mut scan = Scan::new((0.5, 0.5), 15..=767, 16).parked();
        let mut points = vec![];
        while scan.phase == Phase::Coarse {
            let p = scan.command().unwrap();
            points.push(p);
            let v = match p {
                144 => 12.01194,
                80 => 14.95985,
                16 => 18.62302,
                15 => 18.77542,
                208 if !reverse => 10.51149,
                _ => 15.,
            };
            while scan.next.is_none() {
                scan.score("imx650", v);
            }
        }
        assert_eq!(&points[..5], &[208, 144, 80, 16, 15]);
        assert_eq!(points.len(), if reverse { 14 } else { 5 });
        assert_eq!(scan.phase, Phase::Fine);
    }
}

#[test]
fn both_shoulders_on_approach() {
    let r = 15..=767;
    for p in (15..=47).chain(735..=767) {
        let mut plan = search_order(&r, p);
        let count = from_park(&mut plan, p, &r);
        let end = if p < 255 { 15 } else { 767 };
        assert_eq!(plan[count - 1], end);
        assert_eq!(plan[0].abs_diff(p), 192);
        for origin in [255u32, 512] {
            let distance = std::iter::once(origin)
                .chain(plan[..count].iter().copied())
                .zip(plan[..count].iter().copied())
                .map(|(a, b)| a.abs_diff(b))
                .sum::<u32>();
            assert_eq!(distance, origin.abs_diff(end));
        }
    }
}

#[test]
fn true_endpoint_checks_every_observation() {
    let r = 15..=767;
    let mut s = [(207, 9.), (143, 10.), (79, 13.), (15, 18.)];
    assert!(edge_recheck(&s, 15, &r));
    for score in [10., 18., 0., f32::NAN] {
        s[0].1 = score;
        assert!(!edge_recheck(&s, 15, &r));
        assert!(!sustained_edge(&s, 15, &r));
    }
}

// Only for a new tap on an idle telephoto stream. Near a travel end
// test a shorter slope, using fresh data from the newly selected ROI.
// A weak, flat or rising score falls back to the full candidate set.
fn tap_edge(samples: &[(u32, f32)], prior: u32, r: &RangeInclusive<u32>) -> bool {
    let (lo, hi) = (*r.start(), *r.end());
    if hi - lo < 256 || !r.contains(&prior) {
        return false;
    }
    let low = prior - lo <= 16;
    if !low && hi - prior > 16 {
        return false;
    }
    let edge = if low { lo } else { hi };
    let at = |p| samples.iter().find(|s| s.0 == p).map(|s| s.1);
    let inner = |d| at(if low { prior + d } else { prior - d });
    let (Some(end), Some(seed), Some(mid), Some(side)) =
        (at(edge), at(prior), inner(32), inner(64))
    else {
        return false;
    };
    let floor = end.min(seed);
    [end, seed, mid, side]
        .iter()
        .all(|x| x.is_finite() && *x > 0.)
        && floor >= 2.
        && floor >= 0.90 * end.max(seed)
        && mid < 0.97 * floor
        && side < 0.93 * mid
        && side < 0.88 * floor
}

#[test]
fn tap_scope_and_rejection() {
    let r = 15..=767;
    let s = [(81, 12.7), (49, 14.3), (17, 15.5), (15, 15.4)];
    assert!(tap_edge(&s, 17, &r));
    assert!(tap_edge(&s.map(|(x, v)| (782 - x, v)), 765, &r));
    for (i, v) in [
        (0, 14.2),
        (0, 0.),
        (1, 15.3),
        (2, 20.),
        (3, 10.),
        (2, f32::NAN),
    ] {
        let mut bad = s;
        bad[i].1 = v;
        assert!(!tap_edge(&bad, 17, &r));
    }
    for p in r.clone() {
        let mut scan = Scan::new((0.5, 0.5), r.clone(), p);
        scan.tap_fallback();
        let original = search_order(&r, p);
        assert!(original.iter().all(|pos| scan.positions.contains(pos)));
        assert!(scan.positions.iter().all(|pos| r.contains(pos)));
        if p > 31 && p < 751 {
            assert_eq!(scan.positions, original);
        }
        if p == 17 {
            assert_eq!(&scan.positions[..4], &[81, 49, 17, 15]);
        }
    }
}

fn edge_fine(samples: &[(u32, f32)], at: u32) -> bool {
    if samples.len() != 3 || !samples.iter().all(|(_, v)| v.is_finite() && *v > 0.) {
        return false;
    }
    let find = |delta| {
        samples
            .iter()
            .find(|(p, _)| p.abs_diff(at) == delta)
            .map(|(_, v)| *v)
    };
    let (Some(peak), Some(fine), Some(outer)) = (find(0), find(16), find(48)) else {
        return false;
    };
    peak >= 2. && fine < 0.985 * peak && outer < 0.93 * fine && outer < 0.90 * peak
}

#[test]
fn edge_requires_five_fresh_frames_and_falls_back() {
    for (end, prior) in [(15u32, 17u32), (767, 762)] {
        for (values, pass) in [
            ([7., 9.5, 10.], true),
            ([7., 9.95, 10.], false),
            ([11., 10., 9.], false),
            ([0., 1., 2.], false),
            ([1., 1.5, 1.9], false),
        ] {
            let mut scan = Scan::new((0.5, 0.5), 15..=767, prior).tapped();
            for (v, d) in values.into_iter().zip([48, 16, 0]) {
                assert_eq!(scan.command().unwrap().abs_diff(end), d);
                for _ in 0..4 {
                    scan.score("imx650", v);
                    assert!(scan.next.is_none());
                }
                scan.score("imx650", v);
            }
            assert!(scan.scores.is_empty() && scan.frames.is_empty());
            if pass {
                assert_eq!(scan.phase, Phase::Micro);
            } else {
                assert_eq!(scan.phase, Phase::Coarse);
                assert!(
                    search_order(&scan.travel, prior)
                        .iter()
                        .all(|q| scan.positions.contains(q))
                );
            }
        }
    }
}

// A zoom can leave the old focus one or two coarse intervals from
// an end. Demand a measured end and a contiguous decline into the
// remaining travel. No short cut at an endpoint or on a second rise.
fn zoom_shoulder(samples: &[(u32, f32)], prior: u32, r: &RangeInclusive<u32>) -> bool {
    if *r.start() != 15
        || *r.end() != 767
        || samples.len() < 4
        || samples
            .iter()
            .any(|&(p, v)| !r.contains(&p) || !v.is_finite() || v <= 0.)
    {
        return false;
    }
    let (p, m) = peak(samples, prior, false);
    let d = |q: u32| if p < 391 { q - 15 } else { 767 - q };
    let best = d(p);
    if m < 2. || !(1..=160).contains(&best) {
        return false;
    }
    let at = |x| samples.iter().find(|&&(q, _)| d(q) == x).map(|s| s.1);
    let Some(edge) = at(0) else { return false };
    if edge >= m {
        return false;
    }
    let mut q = best;
    let mut prev = m;
    while q > 64 {
        q -= 64;
        let Some(v) = at(q) else { return false };
        if v >= prev {
            return false;
        }
        prev = v;
    }
    if edge > prev {
        return false;
    }
    let mut prev = m;
    let end = samples.iter().map(|s| d(s.0)).max().unwrap();
    // Close to an endpoint we need a third, much lower sample, since
    // the measured near side is too short to show a reliable slope.
    let narrow = best < 32;
    if end < best + if narrow { 192 } else { 128 } || (end - best) % 64 != 0 {
        return false;
    }
    for q in (best + 64..=end).step_by(64) {
        let Some(v) = at(q) else { return false };
        let limit = if narrow {
            match q - best {
                64 => 0.98,
                128 => 0.88,
                _ => 0.67,
            }
        } else if q - best == 64 {
            0.95
        } else {
            0.70
        };
        if v >= prev || v >= m * limit {
            return false;
        }
        prev = v;
    }
    true
}

#[test]
fn zoom_requires_endpoint_and_sustained_fall() {
    let r = 15..=767;
    let samples = [(195, 4.), (131, 5.57), (67, 6.09), (15, 5.89)];
    assert!(zoom_shoulder(&samples, 131, &r));
    assert!(zoom_shoulder(&samples.map(|(x, v)| (782 - x, v)), 651, &r));
    for (i, v) in [(0, 4.7), (1, 6.), (2, f32::NAN), (3, 6.1), (0, 0.)] {
        let mut t = samples;
        t[i].1 = v;
        assert!(!zoom_shoulder(&t, 131, &r));
    }
    for t in [
        [(259, 2.), (195, 4.), (131, 5.57), (67, 6.09)],
        [(259, 2.), (15, 5.89), (131, 5.57), (67, 6.09)],
        [(195, 4.), (131, 5.57), (67, 6.09), (15, 6.2)],
    ] {
        assert!(!zoom_shoulder(&t, 131, &r));
    }
    let mut t = samples.to_vec();
    t.push((259, 4.4));
    assert!(!zoom_shoulder(&t, 131, &r));
}

#[test]
fn narrow_shoulder_needs_more_evidence() {
    let r = 15..=767;
    let mut v = [(17, 5.14), (15, 5.09), (81, 4.96), (145, 4.39), (209, 3.06)];
    assert!(!zoom_shoulder(&v[..4], 17, &r));
    assert!(zoom_shoulder(&v, 17, &r));
    v[4].1 = 4.3;
    assert!(!zoom_shoulder(&v, 17, &r));
}

// At a broad maximum close to the stop, a shorter shoulder can be
// indistinguishable from noise. Require an observed boundary, no gaps,
// and three successive lower samples on the open side before refining.
// Do not use this as a replacement for fine sampling or confirmation.
fn tele_plateau(samples: &[(u32, f32)], prior: u32, r: &RangeInclusive<u32>) -> bool {
    if *r.start() != 15
        || *r.end() != 767
        || samples.len() < 5
        || samples
            .iter()
            .any(|&(q, v)| !r.contains(&q) || !v.is_finite() || v <= 0.)
    {
        return false;
    }
    let (p, m) = peak(samples, prior, false);
    let d = |q: u32| if p < 391 { q - 15 } else { 767 - q };
    let best = d(p);
    if m < 2. || best > 160 {
        return false;
    }
    let mut side: Vec<_> = samples.iter().map(|&(q, v)| (d(q), v)).collect();
    side.sort_unstable_by_key(|v| v.0);
    if side[0].0 != 0
        || side[0].1 < m * 0.82
        || side
            .windows(2)
            .any(|w| w[1].0 - w[0].0 > 64 || w[1].0 == w[0].0)
    {
        return false;
    }
    let last = side.len() - 1;
    let first = last - 2;
    let (a, x) = side[first];
    let (b, y) = side[first + 1];
    let (c, z) = side[last];
    if a < best + 64
        || b - a != 64
        || c - b != 64
        || x >= 0.94 * m
        || y >= x * 0.9
        || z >= y * 0.9
        || z >= m * 0.60
    {
        return false;
    }
    // Reject a dip followed by a second rise outside the noisy top.
    side[..=first].windows(2).all(|w| {
        if w[1].0 <= best {
            w[1].1 >= w[0].1 * 0.98
        } else {
            w[1].1 <= w[0].1 * 1.02 && (w[0].1 >= m * 0.9 || w[1].1 < w[0].1)
        }
    })
}

#[test]
fn plateau_requires_three_independent_drops() {
    let r = 15..=767;
    let data = [
        (93, 4.93),
        (61, 5.08),
        (29, 5.02),
        (15, 5.16),
        (157, 4.14),
        (221, 2.91),
        (285, 2.15),
    ];
    assert!(tele_plateau(&data, 29, &r));
    assert!(tele_plateau(&data.map(|(p, v)| (782 - p, v)), 753, &r));
    for i in 0..data.len() {
        let mut s = data.to_vec();
        s.remove(i);
        if i >= 3 {
            assert!(!tele_plateau(&s, 29, &r));
        }
    }
    for (i, v) in [
        (1, 3.0),
        (2, f32::NAN),
        (3, 0.),
        (4, 5.),
        (5, 4.1),
        (6, 2.89),
    ] {
        let mut s = data;
        s[i].1 = v;
        assert!(!tele_plateau(&s, 29, &r));
    }
}

#[test]
fn completion_sequence_wrap_and_reject() {
    let mut clock = CaptureClock::default();
    assert!(clock.advance(u32::MAX - 1));
    assert!(clock.advance(0));
    assert!(!clock.advance(0));
    assert!(!clock.advance(u32::MAX));
    assert!(clock.advance(1));
    assert_eq!(clock.gaps, 1);
}

#[test]
fn low_tap_does_not_drop_candidates() {
    let r = 15..=767;
    for p in 15..=767 {
        let mut scan = Scan::new((0.5, 0.5), r.clone(), p);
        let mut old = scan.positions.clone();
        scan.approach_low(false);
        if p <= 143 {
            assert_eq!(scan.positions[0], p + if p <= 79 { 192 } else { 128 });
            assert_eq!(scan.positions[scan.head - 1], 15);
            assert!(scan.positions[..scan.head].windows(2).all(|w| w[0] > w[1]));
        } else {
            assert_eq!(old, scan.positions);
        }
        old.sort_unstable();
        scan.positions.sort_unstable();
        assert_eq!(old, scan.positions);
    }
}

#[test]
fn fine_approach_uses_actual_last_command() {
    let mut s = Scan::new((0.5, 0.5), 15..=767, 198);
    assert_eq!(s.command(), Some(198));
    s.begin(Phase::Fine, vec![15, 31, 47]);
    assert_eq!(s.positions, vec![47, 31, 15]);
    assert_eq!(s.command(), Some(47));
    s.begin(Phase::Micro, vec![70, 72, 74]);
    assert_eq!(s.positions, vec![70, 72, 74]);
}

#[test]
fn extra_edge_shoulder_only_on_fallback() {
    let mut s = Scan::new((0.5, 0.5), 15..=767, 15);
    s.tap_fallback();
    s.approach_low(true);
    assert_eq!(&s.positions[..s.head], &[271, 207, 143, 79, 47, 15]);
    let s = Scan::new((0.5, 0.5), 15..=767, 111).tapped();
    assert_eq!(&s.positions[..s.head], &[239, 175, 111, 47, 15]);
}

#[test]
fn live_edge_requires_current_stream_and_long_end() {
    for (prior, ok, goal, edge) in [
        (15, true, 1450, true),
        (31, true, 1393, true),
        (15, false, 1450, false),
        (32, true, 1450, false),
        (15, true, 1392, false),
    ] {
        let s = Scan::new((0.5, 0.5), 15..=767, prior).after_zoom(ok, goal);
        assert_eq!(s.phase == Phase::Edge, edge);
        if edge {
            assert_eq!(s.positions, vec![63, 31, 15]);
        }
    }
}

#[test]
fn folded_touch_reaches_same_sensor_pixel() {
    for (x, y) in [(0.13, 0.17), (0.88, 0.23), (0.51, 0.93)] {
        let (u, v) = sensor_point(x, y, 90, true);
        let (a, b) = sensor_point(x, 1.0 - y, 270, false);
        assert!((u - a).abs() < 1e-6 && (v - b).abs() < 1e-6);
    }
}

#[test]
fn tele_centered_coarse_uses_one_return_trip() {
    let mut scan = Scan::new((0.5, 0.5), 15..=767, 391).parked();
    let mut expected = scan.positions.clone();
    let mut visited = Vec::new();
    for _ in 0..expected.len() {
        let p = scan.command().unwrap();
        visited.push(p);
        for _ in 0..5 {
            scan.score("imx650", if p == 391 { 0.033 } else { 0.017 });
        }
    }
    let travel: u32 = visited.windows(2).map(|p| p[0].abs_diff(p[1])).sum();
    assert!(travel <= 1200, "{visited:?}");
    expected.sort();
    visited.sort();
    assert_eq!(visited, expected);
    assert_eq!(scan.phase, Phase::Check);
}

#[test]
fn tele_textureless_search_keeps_prior_without_confirming_it() {
    for prior in [15, 248, 391, 495, 767] {
        let mut scan = Scan::new((0.5, 0.5), 15..=767, prior).parked();
        let full = scan.positions.len();
        let mut count = 0;
        while let Some(p) = scan.command() {
            let value = if p == 583 { 0.03052 } else { 0.012 };
            for _ in 0..5 {
                scan.score("imx650", value);
            }
            count += 1;
            assert!(count <= full + 1);
            if scan.done() {
                assert_eq!(p, prior);
                assert!(!scan.confirmed(p));
                break;
            }
        }
        assert!(scan.done());
        assert_eq!(count, full + 1);
    }
}
#[test]
fn tele_faint_but_defined_peak_still_refines() {
    let mut scan = Scan::new((0.5, 0.5), 15..=767, 391).parked();
    for _ in 0..scan.positions.len() {
        let p = scan.command().unwrap();
        for _ in 0..5 {
            scan.score("imx650", if p == 455 { 0.07 } else { 0.018 });
        }
    }
    assert_eq!(scan.phase, Phase::Fine);
}

#[cfg(test)]
mod follow_tests {
    use super::*;
    fn plan() -> Scan {
        Scan::new((0.5, 0.5), 15..=767, 391).zoom_follow(false, 1450, Some(Instant::now()), 1.)
    }
    fn sample(scan: &mut Scan, value: f32) -> u32 {
        let p = scan.command().unwrap();
        for _ in 0..5 {
            scan.score("imx650", value);
        }
        p
    }
    #[test]
    fn weak_sweep_then_one_zoom_only() {
        let mut initial = Scan::new((0.5, 0.5), 15..=767, 391).parked();
        for _ in 0..14 {
            sample(&mut initial, 0.018);
        }
        assert!(initial.flat_center());
        let mut scan = plan();
        for expected in [255, 135, 647, 767, 391] {
            assert_eq!(sample(&mut scan, 0.021), expected);
        }
        assert!(scan.done());
        assert!(!scan.confirmed(391));
        assert!(!scan.flat_center());
    }
    #[test]
    fn fresh_texture_anywhere_including_last_check_restarts() {
        for k in 0..5 {
            let mut scan = plan();
            for _ in 0..k {
                sample(&mut scan, 0.012);
            }
            sample(&mut scan, 0.04);
            assert!(!scan.probing && !scan.done());
            assert_eq!(scan.phase, Phase::Coarse);
            assert!(scan.scores.is_empty() && scan.frames.is_empty());
            assert_eq!(scan.positions.len(), 13);
            assert_eq!(scan.command(), Some(455));
        }
    }
    #[test]
    fn no_probe_for_crops_taps_stale_or_confirmed_focus() {
        for (confirmed, crop, point, prior, age) in [
            (true, 1., (0.5, 0.5), 391, 0),
            (false, 1.1, (0.5, 0.5), 391, 0),
            (false, 1., (0.6, 0.5), 391, 0),
            (false, 1., (0.5, 0.5), 391, 9),
            (false, 1., (0.5, 0.5), 248, 0),
        ] {
            let time = Instant::now() - std::time::Duration::from_secs(age);
            let scan =
                Scan::new(point, 15..=767, prior).zoom_follow(confirmed, 1022, Some(time), crop);
            assert!(!scan.probing);
        }
        assert!(!plan().retarget_unmeasured((0.25, 0.25)));
    }
}

#[cfg(test)]
mod local_zoom {
    use super::*;

    fn new(p: u32) -> Scan {
        Scan::new((0.5, 0.5), 15..=767, p)
    }
    fn plan(p: u32) -> Scan {
        new(p).follow_center(true, 1450, None, 1., Some(Instant::now()))
    }
    fn feed(scan: &mut Scan, value: f32) -> u32 {
        let p = scan.command().unwrap();
        for _ in 0..5 {
            scan.score("imx650", value);
            if scan.next.is_some() || scan.done() {
                break;
            }
        }
        p
    }
    fn run(mut scan: Scan, target: u32, curve: &[f32]) -> Scan {
        while !scan.done() {
            assert!(scan.clock.commands < 80);
            let d = scan.next.unwrap().abs_diff(target) as usize;
            feed(&mut scan, curve[d.min(curve.len() - 1)]);
        }
        scan
    }
    // Synthetic green-plane gratings with a defocus-dependent contrast envelope.
    fn chart() -> Vec<f32> {
        let n = 64;
        (0..=128)
            .map(|d| {
                let contrast = 140. * (-0.5 * (d as f32 / 18.).powi(2)).exp();
                let g = (0..n * n)
                    .map(|i| {
                        let (x, y) = ((i % n) as f32, (i / n) as f32);
                        260. + contrast * ((x + 0.3 * y) * 0.27).sin() + 5. * (x * 0.09).sin()
                    })
                    .collect::<Vec<_>>();
                tele_texture(&g, n)
            })
            .collect()
    }
    #[test]
    fn comparison() {
        let curve = chart();
        let mut count = 0;
        let mut moves = [0u64; 2];
        let mut distance = [0u64; 2];
        let mut error = 0;
        for p in [319u32, 351, 391, 455, 512, 617, 703] {
            for target in p - 4..=p + 4 {
                let mut end = [0; 2];
                for (i, s) in [new(p).after_zoom(true, 1450), plan(p)]
                    .into_iter()
                    .enumerate()
                {
                    let first = s.next.unwrap();
                    let a = run(s, target, &curve);
                    let q = a.clock.prev.unwrap();
                    end[i] = q;
                    assert!(a.confirmed(q));
                    assert_eq!(a.local, i == 1, "p={p} target={target}");
                    if a.local {
                        assert!(!a.center_seed(q));
                    }
                    moves[i] += a.clock.commands as u64;
                    distance[i] += a.clock.travel as u64 + first.abs_diff(255) as u64;
                    error = error.max(q.abs_diff(target));
                }
                assert_eq!(end[0], end[1]);
                count += 1;
            }
        }
        println!(
            "LOCAL SUMMARY n={count} commands={moves:?} travel_from_255={distance:?} max_error={error}"
        );
        assert!(error <= 1 && moves[1] < moves[0] && distance[1] < distance[0]);
    }
    #[test]
    fn require_recent_center() {
        let now = Some(Instant::now());
        let old = Some(Instant::now() - std::time::Duration::from_secs(6));
        for s in [
            new(318),
            new(704),
            Scan::new((0.4, 0.5), 15..=767, 391),
            Scan::new((0.5, 0.5), 16..=767, 391),
        ] {
            assert!(!s.follow_center(true, 1022, None, 1., now).local);
        }
        for (yes, goal, crop, t) in [
            (false, 1022, 1., now),
            (true, 1021, 1., now),
            (true, 1451, 1., now),
            (true, 1450, 1.2, now),
            (true, 1022, 1., old),
            (true, 1022, 1., None),
        ] {
            assert!(!new(391).follow_center(yes, goal, None, crop, t).local);
        }
        assert!(new(319).follow_center(true, 1022, None, 1., now).local);
        assert!(!new(391).center_seed(391));
        assert!(run(new(391).parked(), 391, &chart()).center_seed(391));
    }
    fn fallback(s: &Scan) {
        assert!(!s.local && !s.done() && s.frames.is_empty() && s.scores.is_empty());
        assert_eq!(s.phase, Phase::Coarse);
        let other = new(s.prior).parked();
        assert_eq!(s.positions, other.positions);
        assert_eq!(s.next, other.next);
    }
    #[test]
    fn reject_flat_moving_or_invalid() {
        for curve in [
            [2., 10., 2., 10., 10.],
            [2., 10., 2., 1., 5.],
            [2., 10., 2., 5., 9.95],
            [2., 10., 2., f32::NAN, 6.],
            [2., 10., 2., 5., f32::INFINITY],
        ] {
            let mut s = plan(391);
            for v in curve {
                feed(&mut s, v);
                if !s.local {
                    break;
                }
            }
            assert!(!s.local);
            if s.phase == Phase::Fine {
                assert_eq!(s.scores.len(), 2);
                assert_eq!(s.next, Some(391));
                assert_eq!(s.positions.len(), 3);
            } else {
                fallback(&s);
            }
        }
        for v in [0.02, 2.] {
            let s = run(plan(391), 391, &[v]);
            assert!(!s.local);
        }
        for target in [191, 294, 492, 591] {
            let curve = chart();
            let a = run(plan(391), target, &curve);
            let b = run(new(391).parked(), target, &curve);
            assert!(!a.local);
            assert_eq!(a.clock.prev, b.clock.prev);
        }
    }
    #[test]
    fn reject_crop_change_or_tap() {
        let mut s = plan(391);
        for value in [2., 10., 2.] {
            feed(&mut s, value);
        }
        s.command().unwrap();
        s.score("imx650", 12.);
        assert!(!s.retarget_unmeasured((0.3, 0.6)));
        s.cancel_local();
        fallback(&s);
    }
    #[test]
    fn micro_and_stationary_checks() {
        for (m, last) in [(20., 10.), (10., 9.3), (10., 11.1), (10., 10.)] {
            let mut s = plan(391);
            for x in [2., 10., 2., 6., 6.] {
                s.command().unwrap();
                for v in [x, x, 100., x, x] {
                    s.score("imx650", v);
                }
            }
            assert_eq!(s.phase, Phase::Micro);
            for x in [m - 1., m, m - 1.] {
                feed(&mut s, x);
            }
            if m == 10. {
                assert_eq!(s.phase, Phase::Check);
                feed(&mut s, last);
            }
            if m == 10. && last == 10. {
                assert!(s.local && s.confirmed(391));
            } else {
                fallback(&s);
            }
        }
    }
    #[test]
    fn flat_probe_unchanged() {
        let mut s = new(391).follow_center(false, 1022, Some(Instant::now()), 1., None);
        for p in [255, 135, 647, 767, 391] {
            assert_eq!(feed(&mut s, 0.023), p);
        }
        assert!(s.done() && !s.local && !s.center_seed(391) && !s.confirmed(391));
    }
}
