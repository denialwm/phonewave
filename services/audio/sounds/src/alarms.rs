//! The alarms: loops. Dawn, Chime, Bells, Pulse and Classic are the tones
//! Clock has built in, note for note (denial-apps, `libraries/denial-clock`,
//! `src/audio.rs`): an alarm sounds the same with and without this package.
//! Change them there and here together.

use std::f32::consts::TAU;

use crate::synth::{KALIMBA, KEYS, Tone};
use crate::wav::SAMPLE_RATE;

/// LUFS over the whole loop, for the tones that are not Clock's: what
/// Clock's five measure, about.
pub const LOUDNESS: f64 = -17.5;

type Render = fn(&mut [f32], &mut [f32], f32);

pub fn dawn() -> Vec<i16> {
    built_in(4.0, render_dawn)
}

pub fn chime() -> Vec<i16> {
    built_in(3.6, render_chime)
}

pub fn bells() -> Vec<i16> {
    built_in(4.0, render_bells)
}

pub fn pulse() -> Vec<i16> {
    built_in(2.4, render_pulse)
}

pub fn classic() -> Vec<i16> {
    built_in(2.0, render_classic)
}

/// Morning light over water: a rising line that fills up over its eight
/// bars, C major. 100 beats a minute.
pub fn horizon() -> Vec<i16> {
    const EIGHTH: f32 = 60.0 / 100.0 / 2.0;
    let mut tone = Tone::looped(EIGHTH * 64.0);
    #[rustfmt::skip]
    let chords: [[f32; 4]; 8] = [
        [60.0, 67.0, 72.0, 76.0], [57.0, 67.0, 72.0, 76.0],
        [53.0, 69.0, 72.0, 77.0], [55.0, 67.0, 74.0, 79.0],
        [60.0, 72.0, 76.0, 79.0], [57.0, 72.0, 76.0, 81.0],
        [53.0, 72.0, 77.0, 84.0], [55.0, 74.0, 79.0, 83.0],
    ];
    for (bar, chord) in chords.iter().enumerate() {
        let at = |eighth: usize| (bar * 8 + eighth) as f32 * EIGHTH;
        for (i, voice) in [0, 1, 2, 3, 2, 3, 1, 2].into_iter().enumerate() {
            let level = if i == 0 { 0.32 } else { 0.24 };
            tone.play(&KEYS, at(i), chord[voice], level, voice as f32 * 0.2 - 0.3);
        }
        for eighth in [0, 3, 6] {
            tone.play(&KALIMBA, at(eighth), chord[3] + 12.0, 0.14, 0.35);
        }
        tone.swell(at(0), EIGHTH * 10.0, chord[0], 0.07, 0.0);
    }
    tone.room(1.4, 0.22);
    tone.finish(LOUDNESS, f32::MAX)
}

/// One phrase as Clock renders it at full volume.
fn built_in(seconds: f32, render: Render) -> Vec<i16> {
    let frames = (seconds * SAMPLE_RATE as f32) as usize;
    let mut left = vec![0.0; frames];
    let mut right = vec![0.0; frames];
    render(&mut left, &mut right, 0.0);
    left.iter()
        .zip(&right)
        .flat_map(|(&l, &r)| [l, r])
        .map(|x| (x.clamp(-0.95, 0.95) * 32767.0).round() as i16)
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn add_note(
    left: &mut [f32],
    right: &mut [f32],
    start_sec: f32,
    duration_sec: f32,
    freq: f32,
    amp: f32,
    pan: f32,
    harmonics: &[(f32, f32)],
    attack_sec: f32,
    decay_rate: f32,
) {
    let start_frame = (start_sec * SAMPLE_RATE as f32) as usize;
    let len_frames = (duration_sec * SAMPLE_RATE as f32) as usize;
    if start_frame >= left.len() {
        return;
    }
    let end_frame = (start_frame + len_frames).min(left.len());
    let pan_l = (0.5 * (1.0 - pan)).clamp(0.0, 1.0).sqrt();
    let pan_r = (0.5 * (1.0 + pan)).clamp(0.0, 1.0).sqrt();

    for (offset, frame) in (start_frame..end_frame).enumerate() {
        let t = offset as f32 / SAMPLE_RATE as f32;
        let attack = if attack_sec > 0.0 {
            (t / attack_sec).min(1.0)
        } else {
            1.0
        };
        let tail = ((duration_sec - t) / 0.03).clamp(0.0, 1.0);
        let env = attack * (-decay_rate * t).exp() * tail;
        let mut sample = 0.0f32;
        for &(mult, weight) in harmonics {
            sample += (TAU * freq * mult * t).sin() * weight;
        }
        let val = sample * amp * env;
        left[frame] += val * pan_l;
        right[frame] += val * pan_r;
    }
}

/// Warm ascending Fmaj9 marimba/electric-bell arpeggio.
fn render_dawn(left: &mut [f32], right: &mut [f32], base: f32) {
    let harmonics = [(1.0, 0.65), (2.0, 0.22), (3.0, 0.09), (4.0, 0.04)];
    // F4, A4, C5, E5, G5, C5
    let notes = [
        (0.00, 1.4, 349.23, 0.42, -0.25),
        (0.28, 1.4, 440.00, 0.40, -0.10),
        (0.56, 1.5, 523.25, 0.44, 0.10),
        (0.84, 1.6, 659.25, 0.42, 0.25),
        (1.16, 2.0, 783.99, 0.38, 0.05),
        (2.10, 1.5, 523.25, 0.36, -0.15),
        (2.38, 1.5, 659.25, 0.38, 0.15),
    ];
    for (start, dur, freq, amp, pan) in notes {
        add_note(
            left,
            right,
            base + start,
            dur,
            freq,
            amp,
            pan,
            &harmonics,
            0.015,
            2.1,
        );
    }
}

/// Crystalline pentatonic glass chimes.
fn render_chime(left: &mut [f32], right: &mut [f32], base: f32) {
    let harmonics = [(1.0, 0.60), (2.76, 0.22), (5.40, 0.10)];
    // C5, D5, G5, A5, C6
    let notes = [
        (0.00, 1.8, 523.25, 0.42, -0.3),
        (0.32, 1.8, 587.33, 0.38, 0.3),
        (0.64, 2.0, 783.99, 0.42, -0.2),
        (1.00, 2.1, 880.00, 0.38, 0.2),
        (1.42, 2.0, 1046.50, 0.34, 0.0),
    ];
    for (start, dur, freq, amp, pan) in notes {
        add_note(
            left,
            right,
            base + start,
            dur,
            freq,
            amp,
            pan,
            &harmonics,
            0.008,
            1.7,
        );
    }
}

/// Rich resonant bell chords.
fn render_bells(left: &mut [f32], right: &mut [f32], base: f32) {
    let harmonics = [(1.0, 0.55), (2.0, 0.25), (3.0, 0.12), (4.2, 0.08)];
    let strikes = [
        (0.00, 1.8, 440.00, 0.36, -0.2),
        (0.02, 1.8, 554.37, 0.32, 0.2),
        (0.04, 1.8, 659.25, 0.30, 0.0),
        (1.30, 1.8, 493.88, 0.36, -0.2),
        (1.32, 1.8, 659.25, 0.32, 0.2),
        (1.34, 1.8, 739.99, 0.28, 0.0),
    ];
    for (start, dur, freq, amp, pan) in strikes {
        add_note(
            left,
            right,
            base + start,
            dur,
            freq,
            amp,
            pan,
            &harmonics,
            0.006,
            1.6,
        );
    }
}

/// Crisp rhythmic modern synth pulse for heavy sleepers.
fn render_pulse(left: &mut [f32], right: &mut [f32], base: f32) {
    let harmonics = [(1.0, 0.65), (2.0, 0.25), (3.0, 0.10)];
    let steps = [
        (0.00, 0.18, 659.25),
        (0.22, 0.18, 659.25),
        (0.44, 0.28, 880.00),
        (0.95, 0.18, 659.25),
        (1.17, 0.18, 659.25),
        (1.39, 0.36, 987.77),
    ];
    for (start, dur, freq) in steps {
        add_note(
            left,
            right,
            base + start,
            dur,
            freq,
            0.58,
            0.0,
            &harmonics,
            0.005,
            3.5,
        );
    }
}

/// Classic four-beep digital alarm clock cadence.
fn render_classic(left: &mut [f32], right: &mut [f32], base: f32) {
    let harmonics = [(1.0, 0.72), (3.0, 0.20), (5.0, 0.08)];
    for i in 0..4 {
        add_note(
            left,
            right,
            base + i as f32 * 0.16,
            0.10,
            1760.0,
            0.52,
            0.0,
            &harmonics,
            0.004,
            1.2,
        );
    }
}
