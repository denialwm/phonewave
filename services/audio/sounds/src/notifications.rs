//! The notification sounds: short, played once, all equally loud.

use crate::synth::{GLASS, KALIMBA, KEYS, MARIMBA, Tone, WOOD};

/// LUFS over the loudest 400 ms.
pub const LOUDNESS: f64 = -12.0;

const MOMENT: f32 = 0.4;

/// Two notes up, as a question: a message.
pub fn message() -> Vec<i16> {
    let mut tone = Tone::once(1.3);
    tone.play(&MARIMBA, 0.0, 79.0, 0.40, -0.15);
    tone.play(&KALIMBA, 0.11, 86.0, 0.38, 0.15);
    tone.room(0.8, 0.22);
    tone.finish(LOUDNESS, MOMENT)
}

/// One soft bell of two notes: anything else.
pub fn notification() -> Vec<i16> {
    let mut tone = Tone::once(1.4);
    tone.play(&KEYS, 0.0, 76.0, 0.34, -0.2);
    tone.play(&KEYS, 0.018, 83.0, 0.26, 0.2);
    tone.room(0.9, 0.20);
    tone.finish(LOUDNESS, MOMENT)
}

/// A drop into still water, and its smaller echo.
pub fn drop() -> Vec<i16> {
    let mut tone = Tone::once(0.9);
    tone.slide(&MARIMBA, 0.0, 74.0, 86.0, 0.035, 0.42, -0.1);
    tone.slide(&MARIMBA, 0.13, 79.0, 91.0, 0.030, 0.20, 0.3);
    tone.room(0.8, 0.26);
    tone.finish(LOUDNESS, MOMENT)
}

/// Two low wooden notes down.
pub fn pebble() -> Vec<i16> {
    let mut tone = Tone::once(0.9);
    tone.play(&MARIMBA, 0.0, 72.0, 0.46, -0.1);
    tone.play(&MARIMBA, 0.10, 67.0, 0.42, 0.1);
    tone.room(0.6, 0.18);
    tone.finish(LOUDNESS, MOMENT)
}

/// The rim of a glass.
pub fn glass() -> Vec<i16> {
    let mut tone = Tone::once(1.8);
    tone.play(&GLASS, 0.0, 88.0, 0.36, 0.0);
    tone.room(1.2, 0.22);
    tone.finish(LOUDNESS, MOMENT)
}

/// Three quick notes up.
pub fn spark() -> Vec<i16> {
    let mut tone = Tone::once(1.2);
    for (i, note) in [81.0, 85.0, 88.0].into_iter().enumerate() {
        let pan = i as f32 * 0.25 - 0.25;
        tone.play(&KALIMBA, i as f32 * 0.065, note, 0.34, pan);
    }
    tone.room(0.8, 0.22);
    tone.finish(LOUDNESS, MOMENT)
}

/// A knuckle on a wooden door, twice.
pub fn knock() -> Vec<i16> {
    let mut tone = Tone::once(0.7);
    tone.play(&WOOD, 0.0, 64.0, 0.60, -0.05);
    tone.play(&WOOD, 0.14, 62.0, 0.50, 0.05);
    tone.room(0.4, 0.22);
    tone.finish(LOUDNESS, MOMENT)
}

/// A chord that opens.
pub fn bloom() -> Vec<i16> {
    let mut tone = Tone::once(1.9);
    for (i, note) in [69.0, 73.0, 76.0, 83.0].into_iter().enumerate() {
        let start = i as f32 * 0.045;
        let pan = i as f32 * 0.2 - 0.3;
        tone.play(&KEYS, start, note, 0.24, pan);
        tone.swell(start, 1.1, note, 0.06, -pan);
    }
    tone.room(1.2, 0.26);
    tone.finish(LOUDNESS, MOMENT)
}
