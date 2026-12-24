//! What the tones are played on: a stereo buffer that a loop wraps around,
//! a few instruments, a small room, and the final level.

use std::f32::consts::{PI, TAU};

use crate::SAMPLE_RATE;
use crate::loudness::loudest;

const RATE: f32 = SAMPLE_RATE as f32;

/// No sample of a finished tone is above this.
pub const CEILING: f32 = 0.89;

/// The frequency of a note by its MIDI number: 60 is middle C, 69 is 440 Hz.
pub fn hz(note: f32) -> f32 {
    440.0 * 2f32.powf((note - 69.0) / 12.0)
}

/// One partial of a struck or plucked sound: a multiple of the note's
/// frequency, how much of it there is, and how fast it dies away (1/s).
pub struct Partial(pub f32, pub f32, pub f32);

/// A struck or plucked instrument.
pub struct Voice {
    pub partials: &'static [Partial],
    /// Seconds from silence to full.
    pub attack: f32,
    /// Hz the two sides are apart, for width.
    pub spread: f32,
}

/// Steel tines over a wooden box: a clear note with a short, bright start.
pub const KALIMBA: Voice = Voice {
    partials: &[
        Partial(1.0, 0.78, 2.4),
        Partial(2.0, 0.10, 4.0),
        Partial(5.42, 0.09, 14.0),
        Partial(8.9, 0.03, 26.0),
    ],
    attack: 0.004,
    spread: 0.5,
};

/// A rosewood bar over its tube: round, and gone soon.
pub const MARIMBA: Voice = Voice {
    partials: &[
        Partial(1.0, 0.84, 4.2),
        Partial(3.93, 0.13, 13.0),
        Partial(9.24, 0.03, 38.0),
    ],
    attack: 0.005,
    spread: 0.4,
};

/// An electric piano: a bell on top of a warm, long note.
pub const KEYS: Voice = Voice {
    partials: &[
        Partial(1.0, 0.70, 1.3),
        Partial(2.0, 0.19, 2.2),
        Partial(3.0, 0.07, 3.6),
        Partial(7.0, 0.04, 11.0),
    ],
    attack: 0.008,
    spread: 0.7,
};

/// A music box's comb.
pub const MUSIC_BOX: Voice = Voice {
    partials: &[
        Partial(1.0, 0.70, 2.6),
        Partial(2.0, 0.17, 3.8),
        Partial(3.01, 0.09, 6.0),
        Partial(6.2, 0.04, 14.0),
    ],
    attack: 0.004,
    spread: 0.6,
};

/// The rim of a glass, tapped: its partials are not a string's.
pub const GLASS: Voice = Voice {
    partials: &[
        Partial(1.0, 0.72, 2.0),
        Partial(2.76, 0.19, 4.4),
        Partial(5.40, 0.09, 9.0),
    ],
    attack: 0.006,
    spread: 0.8,
};

/// A soft synthesizer note, closed like a filter as it fades.
pub const SOFT_SYNTH: Voice = Voice {
    partials: &[
        Partial(1.0, 0.62, 3.2),
        Partial(2.0, 0.22, 5.2),
        Partial(3.0, 0.10, 8.0),
        Partial(4.0, 0.04, 11.0),
        Partial(5.0, 0.02, 15.0),
    ],
    attack: 0.007,
    spread: 1.0,
};

/// A wooden box knocked with a knuckle.
pub const WOOD: Voice = Voice {
    partials: &[
        Partial(1.0, 0.74, 22.0),
        Partial(2.43, 0.19, 34.0),
        Partial(4.1, 0.07, 55.0),
    ],
    attack: 0.003,
    spread: 0.0,
};

/// A sine that dies away, turned on from frame to frame: a notification does
/// not wait for a sine and an exponential of every partial of every frame.
struct Turn {
    at: (f64, f64),
    step: (f64, f64),
    heard: bool,
}

impl Turn {
    fn new(weight: f32) -> Self {
        Self {
            at: (f64::from(weight), 0.0),
            step: (0.0, 0.0),
            heard: false,
        }
    }

    fn tune(&mut self, frequency: f32, decay: f32, heard: bool) {
        let (sin, cos) = (std::f64::consts::TAU * f64::from(frequency / RATE)).sin_cos();
        let kept = f64::from(-decay / RATE).exp();
        self.step = (cos * kept, sin * kept);
        self.heard = heard;
    }

    fn next(&mut self) -> f32 {
        let ((x, y), (cos, sin)) = (self.at, self.step);
        self.at = (x * cos - y * sin, x * sin + y * cos);
        if self.heard { y as f32 } else { 0.0 }
    }
}

/// A plucked gut string, rounder than steel.
pub const GUT: Voice = Voice {
    partials: &[
        Partial(1.0, 0.60, 2.2),
        Partial(2.0, 0.24, 3.4),
        Partial(3.0, 0.10, 5.4),
        Partial(4.0, 0.04, 8.0),
        Partial(5.0, 0.02, 12.0),
    ],
    attack: 0.004,
    spread: 0.4,
};

/// An old game's square wave, its corners rounded off.
pub const CHIP: Voice = Voice {
    partials: &[
        Partial(1.0, 0.70, 5.0),
        Partial(3.0, 0.19, 6.5),
        Partial(5.0, 0.08, 9.0),
        Partial(7.0, 0.03, 13.0),
    ],
    attack: 0.003,
    spread: 0.6,
};

/// A stereo tone being made. In a loop, what runs past the end goes on at
/// the start, so the last frame leads into the first.
pub struct Tone {
    pub left: Vec<f32>,
    pub right: Vec<f32>,
    looped: bool,
}

impl Tone {
    pub fn looped(seconds: f32) -> Self {
        Self::new(seconds, true)
    }

    pub fn once(seconds: f32) -> Self {
        Self::new(seconds, false)
    }

    fn new(seconds: f32, looped: bool) -> Self {
        let frames = (seconds * RATE).round() as usize;
        Self {
            left: vec![0.0; frames],
            right: vec![0.0; frames],
            looped,
        }
    }

    /// Adds one frame at `frame`, wrapped around a loop.
    fn add(&mut self, frame: usize, left: f32, right: f32) {
        let frames = self.left.len();
        let frame = if self.looped { frame % frames } else { frame };
        if frame < frames {
            self.left[frame] += left;
            self.right[frame] += right;
        }
    }

    /// Plays `note` (MIDI) at `start` seconds, `level` 0 to 1, `pan` from -1,
    /// left, to 1.
    pub fn play(&mut self, voice: &Voice, start: f32, note: f32, level: f32, pan: f32) {
        self.slide(voice, start, note, note, 0.0, level, pan);
    }

    /// As [`Self::play`], reaching `note` from `from` within `glide` seconds.
    #[allow(clippy::too_many_arguments)]
    pub fn slide(
        &mut self,
        voice: &Voice,
        start: f32,
        from: f32,
        note: f32,
        glide: f32,
        level: f32,
        pan: f32,
    ) {
        let (pan_left, pan_right) = panned(pan);
        let first = (start * RATE).round() as usize;
        // Until its slowest partial is 60 dB down.
        let slowest = voice.partials.iter().fold(f32::MAX, |s, p| s.min(p.2));
        let seconds = 6.9 / slowest;
        let mut strings: Vec<[Turn; 2]> = voice
            .partials
            .iter()
            .map(|&Partial(_, weight, _)| [Turn::new(weight), Turn::new(weight)])
            .collect();
        let mut tuned = f32::NAN;
        for offset in 0..(seconds * RATE) as usize {
            let t = offset as f32 / RATE;
            let bend = if glide > 0.0 { (-t / glide).exp() } else { 0.0 };
            // Tuned again only while it slides.
            let pitch = note + (from - note) * if bend > 1e-4 { bend } else { 0.0 };
            if pitch != tuned {
                tuned = pitch;
                for (sides, &Partial(multiple, _, decay)) in strings.iter_mut().zip(voice.partials)
                {
                    let frequency = hz(pitch) * multiple;
                    // Nothing near what 48 kHz can hold.
                    let heard = frequency < 15_000.0;
                    let apart = voice.spread * 0.5;
                    sides[0].tune(frequency - apart, decay, heard);
                    sides[1].tune(frequency + apart, decay, heard);
                }
            }
            let (mut l, mut r) = (0.0, 0.0);
            for [left, right] in &mut strings {
                l += left.next();
                r += right.next();
            }
            let level = level * rise(t / voice.attack) * rise((seconds - t) / 0.05);
            self.add(first + offset, l * level * pan_left, r * level * pan_right);
        }
    }

    /// A held note that swells and fades over `seconds`.
    pub fn swell(&mut self, start: f32, seconds: f32, note: f32, level: f32, pan: f32) {
        let (pan_left, pan_right) = panned(pan);
        let first = (start * RATE).round() as usize;
        let frequency = hz(note);
        for offset in 0..(seconds * RATE) as usize {
            let t = offset as f32 / RATE;
            let envelope = level * (PI * t / seconds).sin().powi(2);
            let voice = |apart: f32| {
                let (sin, cos) = (TAU * (frequency + apart) * t).sin_cos();
                // The second and the third harmonic follow from the first.
                sin + 0.16 * (2.0 * sin * cos) + 0.05 * (3.0 * sin - 4.0 * sin * sin * sin)
            };
            self.add(
                first + offset,
                voice(-0.35) * envelope * pan_left,
                voice(0.35) * envelope * pan_right,
            );
        }
    }

    /// Echoes `times` times, `every` seconds apart, each `keep` as loud as
    /// the one before and on the other side.
    pub fn echo(&mut self, every: f32, keep: f32, times: usize) {
        let (left, right) = (self.left.clone(), self.right.clone());
        for time in 1..=times {
            let delay = (every * time as f32 * RATE).round() as usize;
            let gain = keep.powi(time as i32);
            for i in 0..left.len() {
                let (l, r) = (left[i] * gain, right[i] * gain);
                if time % 2 == 1 {
                    self.add(i + delay, r, l);
                } else {
                    self.add(i + delay, l, r);
                }
            }
        }
    }

    /// Puts the tone in a room: `wet` of it is the room's answer, which
    /// takes `seconds` to die away.
    pub fn room(&mut self, seconds: f32, wet: f32) {
        // Prime lengths, so the echoes never line up into a ring.
        let sides = [
            [1_433usize, 1_601, 1_867, 2_053, 2_251, 2_399],
            [1_481usize, 1_637, 1_823, 2_081, 2_281, 2_447],
        ];
        let input: Vec<f32> = (self.left.iter().zip(&self.right))
            .map(|(l, r)| (l + r) * 0.5)
            .collect();
        // A loop's room already holds the end of the round before.
        let rounds = if self.looped { 2 } else { 1 };
        for (side, combs) in sides.iter().enumerate() {
            let mut room = Room::new(combs, seconds);
            let mut answer = Vec::new();
            for _ in 0..rounds {
                answer = input.iter().map(|&x| room.run(x)).collect();
            }
            let out = if side == 0 {
                &mut self.left
            } else {
                &mut self.right
            };
            for (dry, wet_sample) in out.iter_mut().zip(answer) {
                *dry += wet_sample * wet;
            }
        }
    }

    /// The finished samples: no offset, silence at both ends of a tone
    /// played once, and as loud as `target` LUFS over its loudest `window`
    /// seconds. Peaks above the ceiling are bent under it, never cut.
    pub fn finish(mut self, target: f64, window: f32) -> Vec<i16> {
        for side in [&mut self.left, &mut self.right] {
            let mean = side.iter().map(|&x| f64::from(x)).sum::<f64>() / side.len() as f64;
            for sample in side.iter_mut() {
                *sample -= mean as f32;
            }
            if !self.looped {
                let frames = side.len();
                let fade = (0.12 * RATE) as usize;
                for (i, sample) in side.iter_mut().enumerate() {
                    *sample *= rise(i as f32 / 48.0) * rise((frames - 1 - i) as f32 / fade as f32);
                }
            }
        }
        // Bending the peaks costs some loudness: ask again until it is there.
        let mut gain = 1.0f32;
        for _ in 0..12 {
            let bent = |side: &[f32]| side.iter().map(|&x| bend(x * gain)).collect::<Vec<_>>();
            let short = target - loudest(&bent(&self.left), &bent(&self.right), window);
            if short.abs() < 0.02 {
                break;
            }
            gain *= 10f64.powf(short / 20.0) as f32;
        }
        self.left
            .iter()
            .zip(&self.right)
            .flat_map(|(&l, &r)| [l, r])
            .map(|x| (bend(x * gain) * 32767.0).round() as i16)
            .collect()
    }
}

/// Straight up to 0.6, then ever flatter towards the ceiling.
fn bend(x: f32) -> f32 {
    const STRAIGHT: f32 = 0.6;
    let size = x.abs();
    if size <= STRAIGHT {
        return x;
    }
    let room = CEILING - STRAIGHT;
    x.signum() * (STRAIGHT + room * ((size - STRAIGHT) / room).tanh())
}

/// Half a cosine from 0 to 1.
fn rise(t: f32) -> f32 {
    0.5 * (1.0 - (PI * t.clamp(0.0, 1.0)).cos())
}

fn panned(pan: f32) -> (f32, f32) {
    let side = |x: f32| (0.5 * x).clamp(0.0, 1.0).sqrt();
    (side(1.0 - pan), side(1.0 + pan))
}

/// Six damped combs and two all-passes, after Schroeder.
struct Room {
    combs: Vec<(Vec<f32>, usize, f32, f32)>,
    passes: Vec<(Vec<f32>, usize)>,
}

impl Room {
    fn new(combs: &[usize], seconds: f32) -> Self {
        Self {
            combs: combs
                .iter()
                .map(|&length| {
                    let keep = 10f32.powf(-3.0 * length as f32 / (seconds * RATE));
                    (vec![0.0; length], 0, keep, 0.0)
                })
                .collect(),
            passes: [241usize, 577]
                .iter()
                .map(|&length| (vec![0.0; length], 0))
                .collect(),
        }
    }

    fn run(&mut self, x: f32) -> f32 {
        let mut sum = 0.0;
        for (line, at, keep, low) in &mut self.combs {
            let out = line[*at];
            // The highs die first, as in a furnished room.
            *low += 0.35 * (out - *low);
            line[*at] = x + *low * *keep;
            *at = if *at + 1 == line.len() { 0 } else { *at + 1 };
            sum += out;
        }
        let mut y = sum / self.combs.len() as f32;
        for (line, at) in &mut self.passes {
            let held = line[*at];
            let into = y + held * 0.5;
            line[*at] = into;
            y = held - into * 0.5;
            *at = if *at + 1 == line.len() { 0 } else { *at + 1 };
        }
        y
    }
}
