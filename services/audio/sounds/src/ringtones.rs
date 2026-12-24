//! The ringtones: loops, all as loud as Denial's own.

use crate::synth::{CHIP, GLASS, GUT, KALIMBA, KEYS, MARIMBA, MUSIC_BOX, SOFT_SYNTH, Tone};

/// LUFS over the whole loop: about what Denial's own measures.
pub const LOUDNESS: f64 = -12.5;

const WHOLE: f32 = f32::MAX;

/// Kalimba over a held chord, D major. 96 beats a minute, four bars.
pub fn lantern() -> Vec<i16> {
    const EIGHTH: f32 = 60.0 / 96.0 / 2.0;
    let mut tone = Tone::looped(EIGHTH * 32.0);
    #[rustfmt::skip]
    let tune: [(usize, f32); 23] = [
        (0, 74.0), (2, 78.0), (3, 81.0), (5, 78.0), (6, 76.0),
        (8, 74.0), (10, 78.0), (11, 83.0), (13, 81.0),
        (16, 79.0), (18, 83.0), (19, 86.0), (21, 83.0), (22, 81.0),
        (24, 81.0), (26, 78.0), (27, 76.0), (29, 78.0),
        // The thumb's low notes.
        (0, 62.0), (8, 59.0), (16, 55.0), (24, 57.0), (28, 61.0),
    ];
    for (i, &(at, note)) in tune.iter().enumerate() {
        let pan = if note < 65.0 { 0.0 } else { [-0.3, 0.3][i % 2] };
        let level = if at % 8 == 0 { 0.42 } else { 0.34 };
        tone.play(&KALIMBA, at as f32 * EIGHTH, note, level, pan);
    }
    tone.echo(EIGHTH * 3.0, 0.24, 2);
    let bar = EIGHTH * 8.0;
    for (i, chord) in [[62.0, 66.0], [59.0, 66.0], [55.0, 62.0], [57.0, 64.0]]
        .into_iter()
        .enumerate()
    {
        for (note, pan) in chord.into_iter().zip([-0.4, 0.4]) {
            tone.swell(i as f32 * bar, bar * 1.25, note, 0.05, pan);
        }
    }
    tone.room(1.3, 0.22);
    tone.finish(LOUDNESS, WHOLE)
}

/// Electric piano in slow waves of six, F major. Four bars.
pub fn tide() -> Vec<i16> {
    const STEP: f32 = 0.25;
    let mut tone = Tone::looped(STEP * 48.0);
    #[rustfmt::skip]
    let bars: [[f32; 6]; 4] = [
        [53.0, 60.0, 64.0, 67.0, 72.0, 69.0],
        [57.0, 60.0, 64.0, 67.0, 71.0, 67.0],
        [50.0, 57.0, 60.0, 64.0, 69.0, 65.0],
        [46.0, 53.0, 57.0, 62.0, 65.0, 60.0],
    ];
    for (bar, notes) in bars.iter().enumerate() {
        for (i, &note) in notes.iter().enumerate() {
            // Up in six steps, then the same way back.
            let pan = i as f32 * 0.12 - 0.3;
            let start = (bar * 12 + i) as f32 * STEP;
            tone.play(&KEYS, start, note + 12.0, 0.30 - i as f32 * 0.012, pan);
            if (1..5).contains(&i) {
                let back = (bar * 12 + 12 - i) as f32 * STEP;
                tone.play(&KEYS, back, note + 12.0, 0.20, -pan);
            }
        }
        tone.swell(bar as f32 * 3.0, 3.8, notes[0] + 12.0, 0.07, 0.0);
    }
    tone.room(1.8, 0.26);
    tone.finish(LOUDNESS, WHOLE)
}

/// A light marimba tune, C major. 120 beats a minute, four bars.
pub fn meadow() -> Vec<i16> {
    const SIXTEENTH: f32 = 0.125;
    let mut tone = Tone::looped(SIXTEENTH * 64.0);
    #[rustfmt::skip]
    let tune: [(usize, f32); 24] = [
        (0, 79.0), (3, 76.0), (6, 79.0), (8, 81.0), (11, 79.0), (14, 76.0),
        (16, 74.0), (19, 76.0), (22, 79.0), (24, 76.0), (28, 72.0),
        (32, 77.0), (35, 81.0), (38, 84.0), (40, 81.0), (43, 79.0), (46, 77.0),
        (48, 76.0), (51, 79.0), (54, 74.0), (56, 79.0), (59, 77.0), (60, 76.0), (62, 74.0),
    ];
    for &(at, note) in &tune {
        let pan = (note - 77.0) * 0.06;
        tone.play(&MARIMBA, at as f32 * SIXTEENTH, note, 0.44, pan);
    }
    #[rustfmt::skip]
    let low: [(usize, f32); 12] = [
        (0, 60.0), (6, 64.0), (12, 67.0), (16, 57.0), (22, 60.0), (28, 64.0),
        (32, 53.0), (38, 57.0), (44, 60.0), (48, 55.0), (54, 59.0), (60, 62.0),
    ];
    for &(at, note) in &low {
        tone.play(&MARIMBA, at as f32 * SIXTEENTH, note, 0.30, -0.1);
    }
    tone.echo(SIXTEENTH * 3.0, 0.18, 1);
    tone.room(0.9, 0.20);
    tone.finish(LOUDNESS, WHOLE)
}

/// A music box waltz, G major. 144 beats a minute, eight bars.
pub fn carousel() -> Vec<i16> {
    const BEAT: f32 = 60.0 / 144.0;
    let mut tone = Tone::looped(BEAT * 24.0);
    #[rustfmt::skip]
    let tune: [(f32, f32); 17] = [
        (0.0, 83.0), (2.0, 86.0), (3.0, 91.0), (5.0, 90.0),
        (6.0, 88.0), (7.0, 86.0), (8.0, 88.0), (9.0, 86.0), (11.0, 83.0),
        (12.0, 84.0), (14.0, 88.0), (15.0, 86.0), (17.0, 83.0),
        (18.0, 81.0), (19.0, 83.0), (20.0, 84.0), (21.0, 81.0),
    ];
    for &(at, note) in &tune {
        tone.play(&MUSIC_BOX, at * BEAT, note, 0.36, (note - 86.0) * 0.05);
    }
    // One, two, three.
    #[rustfmt::skip]
    let chords: [[f32; 3]; 8] = [
        [55.0, 71.0, 74.0], [59.0, 71.0, 74.0], [60.0, 72.0, 76.0], [55.0, 71.0, 74.0],
        [57.0, 72.0, 76.0], [55.0, 71.0, 74.0], [57.0, 72.0, 78.0], [62.0, 72.0, 78.0],
    ];
    for (bar, [low, middle, high]) in chords.into_iter().enumerate() {
        let start = bar as f32 * 3.0 * BEAT;
        tone.play(&MUSIC_BOX, start, low + 12.0, 0.26, -0.2);
        tone.play(&MUSIC_BOX, start + BEAT, middle, 0.13, 0.25);
        tone.play(&MUSIC_BOX, start + BEAT, high, 0.13, 0.35);
        tone.play(&MUSIC_BOX, start + 2.0 * BEAT, middle, 0.11, 0.25);
        tone.play(&MUSIC_BOX, start + 2.0 * BEAT, high, 0.11, 0.35);
    }
    tone.room(1.4, 0.24);
    tone.finish(LOUDNESS, WHOLE)
}

/// Soft synthesizer sixteenths on the move, E minor. 108 beats a minute,
/// four bars.
pub fn night_train() -> Vec<i16> {
    const SIXTEENTH: f32 = 60.0 / 108.0 / 4.0;
    let mut tone = Tone::looped(SIXTEENTH * 64.0);
    #[rustfmt::skip]
    let chords: [[f32; 4]; 4] = [
        [64.0, 71.0, 74.0, 79.0],
        [60.0, 71.0, 76.0, 79.0],
        [67.0, 71.0, 74.0, 78.0],
        [62.0, 69.0, 74.0, 78.0],
    ];
    let order = [0, 2, 1, 3, 2, 1, 3, 2, 0, 3, 1, 2, 3, 1, 2, 3];
    for (bar, chord) in chords.iter().enumerate() {
        for (i, &voice) in order.iter().enumerate() {
            let level = match i {
                0 | 6 | 12 => 0.36,
                _ if i % 2 == 0 => 0.25,
                _ => 0.18,
            };
            let pan = [-0.3, 0.25, -0.25, 0.25][voice];
            let start = (bar * 16 + i) as f32 * SIXTEENTH;
            tone.play(&SOFT_SYNTH, start, chord[voice], level, pan);
        }
        for beat in [0, 6, 10] {
            let start = (bar * 16 + beat) as f32 * SIXTEENTH;
            tone.play(&SOFT_SYNTH, start, chord[0] - 12.0, 0.26, 0.0);
        }
    }
    tone.echo(SIXTEENTH * 3.0, 0.30, 3);
    tone.room(1.2, 0.18);
    tone.finish(LOUDNESS, WHOLE)
}

/// Rubbed and tapped glasses, wide and slow, A major. Four bars.
pub fn aurora() -> Vec<i16> {
    let mut tone = Tone::looped(12.0);
    #[rustfmt::skip]
    let tune: [(f32, f32, f32); 12] = [
        (0.0, 73.0, -0.4), (0.75, 76.0, 0.2), (1.5, 81.0, 0.4),
        (3.0, 80.0, -0.3), (3.75, 76.0, 0.3), (4.5, 73.0, -0.1),
        (6.0, 74.0, 0.4), (6.75, 78.0, -0.2), (7.5, 83.0, -0.4),
        (9.0, 81.0, 0.3), (9.75, 80.0, -0.3), (10.5, 76.0, 0.1),
    ];
    for &(start, note, pan) in &tune {
        tone.play(&GLASS, start, note, 0.34, pan);
    }
    #[rustfmt::skip]
    let chords: [[f32; 3]; 4] = [
        [57.0, 64.0, 73.0], [54.0, 61.0, 69.0], [50.0, 62.0, 66.0], [52.0, 64.0, 71.0],
    ];
    for (bar, chord) in chords.iter().enumerate() {
        for (&note, pan) in chord.iter().zip([0.0, -0.5, 0.5]) {
            tone.swell(bar as f32 * 3.0, 4.2, note, 0.11, pan);
        }
    }
    tone.room(2.4, 0.34);
    tone.finish(LOUDNESS, WHOLE)
}

/// Two warm bells struck in turn, as a telephone did: two rings, a rest.
pub fn telephone() -> Vec<i16> {
    let mut tone = Tone::looped(4.0);
    for ring in [0.0, 1.0] {
        // Fourteen strokes in 0.7 seconds, the first and last lighter.
        for stroke in 0..14 {
            let along = stroke as f32 / 13.0;
            let level = 0.13 + 0.11 * (std::f32::consts::PI * along).sin();
            let (note, pan) = [(76.0, -0.25), (80.0, 0.25)][stroke % 2];
            let start = ring + stroke as f32 * 0.05;
            tone.play(&KEYS, start, note, level, pan);
            tone.play(&KALIMBA, start, note + 12.0, level * 0.35, -pan);
        }
    }
    tone.room(0.9, 0.18);
    tone.finish(LOUDNESS, WHOLE)
}

/// A guitar picked with the thumb and two fingers, D major. 100 beats a
/// minute, four bars.
pub fn harbor() -> Vec<i16> {
    const EIGHTH: f32 = 60.0 / 100.0 / 2.0;
    let mut tone = Tone::looped(EIGHTH * 32.0);
    // Bass, then the three strings above it: D, B minor, G, A.
    #[rustfmt::skip]
    let chords: [[f32; 5]; 4] = [
        [50.0, 57.0, 62.0, 66.0, 69.0],
        [47.0, 54.0, 62.0, 66.0, 71.0],
        [43.0, 55.0, 62.0, 67.0, 71.0],
        [45.0, 57.0, 61.0, 64.0, 69.0],
    ];
    for (bar, chord) in chords.iter().enumerate() {
        for (i, string) in [0, 2, 3, 4, 1, 3, 2, 3].into_iter().enumerate() {
            let level = if i % 4 == 0 { 0.36 } else { 0.26 };
            let pan = string as f32 * 0.12 - 0.24;
            let start = (bar * 8 + i) as f32 * EIGHTH;
            tone.play(&GUT, start, chord[string] + 12.0, level, pan);
        }
    }
    // The tune over it.
    #[rustfmt::skip]
    let tune: [(usize, f32); 14] = [
        (0, 90.0), (3, 88.0), (4, 86.0), (6, 81.0),
        (8, 83.0), (11, 86.0), (12, 85.0), (14, 83.0),
        (16, 83.0), (19, 86.0), (20, 88.0),
        (24, 88.0), (27, 85.0), (28, 81.0),
    ];
    for &(at, note) in &tune {
        tone.play(&GUT, at as f32 * EIGHTH, note, 0.34, 0.15);
    }
    tone.room(1.2, 0.22);
    tone.finish(LOUDNESS, WHOLE)
}

/// The next level, C major. 132 beats a minute, four bars.
pub fn arcade() -> Vec<i16> {
    const SIXTEENTH: f32 = 60.0 / 132.0 / 4.0;
    let mut tone = Tone::looped(SIXTEENTH * 64.0);
    #[rustfmt::skip]
    let tune: [(usize, f32); 25] = [
        (0, 76.0), (2, 79.0), (4, 84.0), (7, 83.0), (10, 79.0), (12, 81.0), (14, 79.0),
        (16, 77.0), (18, 81.0), (20, 84.0), (23, 86.0), (26, 84.0), (28, 81.0),
        (32, 76.0), (34, 79.0), (36, 84.0), (39, 88.0), (42, 86.0), (44, 84.0), (46, 81.0),
        (48, 83.0), (51, 79.0), (54, 83.0), (56, 86.0), (60, 83.0),
    ];
    for &(at, note) in &tune {
        tone.play(&CHIP, at as f32 * SIXTEENTH, note, 0.30, 0.1);
    }
    // The bass jumps an octave on every other eighth.
    for (bar, root) in [48.0, 53.0, 57.0, 55.0].into_iter().enumerate() {
        for step in 0..8 {
            let start = (bar * 16 + step * 2) as f32 * SIXTEENTH;
            let note = root + if step % 2 == 0 { 0.0 } else { 12.0 };
            tone.play(&CHIP, start, note, 0.20, -0.15);
        }
    }
    tone.echo(SIXTEENTH * 3.0, 0.22, 2);
    tone.room(0.6, 0.12);
    tone.finish(LOUDNESS, WHOLE)
}

/// Bells that run after each other over a pulse, A minor. 116 beats a
/// minute, four bars: the one to hear from another room.
pub fn comet() -> Vec<i16> {
    const SIXTEENTH: f32 = 60.0 / 116.0 / 4.0;
    let mut tone = Tone::looped(SIXTEENTH * 64.0);
    #[rustfmt::skip]
    let chords: [[f32; 4]; 4] = [
        [81.0, 84.0, 88.0, 91.0],
        [77.0, 84.0, 88.0, 93.0],
        [79.0, 84.0, 88.0, 91.0],
        [79.0, 83.0, 86.0, 91.0],
    ];
    // Three, three, two: it falls over itself and lands on the beat.
    let hits = [(0, 0), (3, 2), (6, 3), (8, 1), (11, 2), (14, 3)];
    for (bar, chord) in chords.iter().enumerate() {
        for &(at, voice) in &hits {
            let start = (bar * 16 + at) as f32 * SIXTEENTH;
            let pan = voice as f32 * 0.2 - 0.3;
            tone.play(&MUSIC_BOX, start, chord[voice], 0.36, pan);
            tone.play(&MARIMBA, start, chord[voice] - 12.0, 0.26, -pan);
        }
        for beat in 0..4 {
            let start = (bar * 16 + beat * 4) as f32 * SIXTEENTH;
            tone.play(&SOFT_SYNTH, start, chord[0] - 24.0, 0.26, 0.0);
        }
    }
    tone.echo(SIXTEENTH * 3.0, 0.26, 2);
    tone.room(1.1, 0.20);
    tone.finish(LOUDNESS, WHOLE)
}
