//! Pure-Rust synthesizer for the default incoming-call ringtone.
//!
//! It is also `ringtones/Denial.wav` of the denial-sounds package
//! (`services/audio/sounds`, which compiles this file): one tone, here for a
//! phone without the package and for a chosen file that cannot play.
//!
//! Renders an 8-second, 48 kHz 16-bit stereo PCM loop: a calm Gmaj9 / Em9
//! felt-marimba and glass-harp motif over a soft breathing pad and low-passed
//! stereo shimmer tail. Every note, swell, delay tap and filter wraps modulo
//! the loop length so repeated playback is gapless and click-free across the
//! boundary.

use std::f32::consts::{PI, TAU};

/// Playback sample rate in Hz.
pub const SAMPLE_RATE: u32 = 48_000;

/// Stereo channel count.
pub const CHANNELS: u8 = 2;

/// Duration of one seamless cycle in seconds.
const LOOP_SECS: usize = 8;

/// Stereo frames per loop cycle.
const LOOP_FRAMES: usize = SAMPLE_RATE as usize * LOOP_SECS;

/// Interleaved 16-bit stereo PCM loop (`[L0, R0, L1, R1, ...]`).
pub struct Ringtone {
    pub pcm: Vec<i16>,
}

impl Ringtone {
    /// Synthesizes the default relaxing, loopable ringtone.
    pub fn generate() -> Self {
        let mut dry_l = vec![0.0f32; LOOP_FRAMES];
        let mut dry_r = vec![0.0f32; LOOP_FRAMES];
        let mut pad_l = vec![0.0f32; LOOP_FRAMES];
        let mut pad_r = vec![0.0f32; LOOP_FRAMES];

        // Bar 1 (0.0..4.0 s): warm Gmaj9 -> Dadd9/F# rising motif.
        // Bar 2 (4.0..8.0 s): gentle Em9 -> Cmaj9 answering phrase whose tail
        // wraps seamlessly across 8.0 s -> 0.0 s back into D4 -> G4.
        let melody: &[(f32, f32, f32, f32, f32)] = &[
            // (start_s, dur_s, freq_hz, amp, pan)
            (0.00, 2.8, 293.66, 0.25, -0.22), // D4
            (0.28, 2.6, 392.00, 0.31, -0.12), // G4
            (0.56, 2.4, 440.00, 0.29, 0.08),  // A4
            (0.86, 2.6, 493.88, 0.34, 0.22),  // B4
            (1.22, 3.0, 587.33, 0.36, -0.08), // D5
            (1.64, 3.0, 739.99, 0.27, 0.18),  // F#5
            (2.24, 2.6, 587.33, 0.28, -0.15), // D5
            (2.62, 2.4, 440.00, 0.24, 0.10),  // A4
            (4.00, 2.8, 329.63, 0.25, 0.20),  // E4
            (4.28, 2.6, 392.00, 0.30, 0.10),  // G4
            (4.56, 2.6, 493.88, 0.33, -0.10), // B4
            (4.86, 2.8, 587.33, 0.34, -0.22), // D5
            (5.22, 3.0, 659.25, 0.31, 0.12),  // E5
            (5.64, 3.0, 783.99, 0.24, -0.16), // G5
            (6.24, 2.8, 587.33, 0.27, 0.14),  // D5
            (6.62, 2.8, 493.88, 0.26, -0.08), // B4 (tail wraps into bar 1)
        ];

        for &(start, dur, freq, amp, pan) in melody {
            add_pluck(&mut dry_l, &mut dry_r, start, dur, freq, amp, pan);
        }

        // Soft, breathing chord swells underneath the melody.
        let swells: &[(f32, f32, f32, f32, f32)] = &[
            // Bar 1: Gmaj9 halo (G3, D4, B4)
            (0.05, 3.7, 196.00, 0.045, -0.18),
            (0.10, 3.7, 293.66, 0.040, 0.18),
            (0.15, 3.6, 493.88, 0.025, 0.00),
            // Bar 2: Em9 / Cmaj9 halo (C4, E4, B4 -> resolves gently to G)
            (4.05, 3.7, 261.63, 0.042, 0.18),
            (4.10, 3.7, 329.63, 0.038, -0.18),
            (4.15, 3.6, 493.88, 0.025, 0.00),
        ];

        for &(start, dur, freq, amp, pan) in swells {
            add_pad_swell(&mut pad_l, &mut pad_r, start, dur, freq, amp, pan);
        }

        // Circular stereo shimmer delay on the plucked motif.
        let mut wet_l = vec![0.0f32; LOOP_FRAMES];
        let mut wet_r = vec![0.0f32; LOOP_FRAMES];
        let taps: &[(f32, f32, bool)] = &[
            (0.37, 0.26, true),
            (0.73, 0.17, false),
            (1.13, 0.11, true),
            (1.57, 0.07, false),
        ];
        for &(delay_s, gain, cross) in taps {
            let delay = (delay_s * SAMPLE_RATE as f32).round() as usize;
            for i in 0..LOOP_FRAMES {
                let src = (i + LOOP_FRAMES - delay) % LOOP_FRAMES;
                if cross {
                    wet_l[i] += dry_r[src] * gain;
                    wet_r[i] += dry_l[src] * gain;
                } else {
                    wet_l[i] += dry_l[src] * gain;
                    wet_r[i] += dry_r[src] * gain;
                }
            }
        }
        // Soften the delay tail with a circular one-pole low-pass (~1.6 kHz)
        // so echoes sit warmly behind the direct plucks.
        circular_lowpass(&mut wet_l, 1600.0);
        circular_lowpass(&mut wet_r, 1600.0);

        let mut left = vec![0.0f32; LOOP_FRAMES];
        let mut right = vec![0.0f32; LOOP_FRAMES];
        for i in 0..LOOP_FRAMES {
            left[i] = dry_l[i] + wet_l[i] * 0.72 + pad_l[i];
            right[i] = dry_r[i] + wet_r[i] * 0.72 + pad_r[i];
        }

        remove_dc(&mut left);
        remove_dc(&mut right);

        // Gentle soft-clip and normalize to 0.86 peak for clean headroom.
        let peak = left
            .iter()
            .chain(right.iter())
            .fold(0.0f32, |acc, &x| acc.max(x.abs()));
        let scale = if peak > 1e-6 { 0.86 / peak } else { 1.0 };

        let mut pcm = Vec::with_capacity(LOOP_FRAMES * usize::from(CHANNELS));
        for i in 0..LOOP_FRAMES {
            let l = ((left[i] * scale).clamp(-0.98, 0.98) * 32767.0).round() as i16;
            let r = ((right[i] * scale).clamp(-0.98, 0.98) * 32767.0).round() as i16;
            pcm.push(l);
            pcm.push(r);
        }
        Self { pcm }
    }
}

/// Adds one warm felt-marimba / harp note wrapped circularly around the loop.
/// Higher harmonics decay faster than the fundamental so the attack feels
/// delicate and crystalline while the sustain settles into pure warmth.
fn add_pluck(
    left: &mut [f32],
    right: &mut [f32],
    start_s: f32,
    dur_s: f32,
    freq: f32,
    amp: f32,
    pan: f32,
) {
    let start_frame = (start_s * SAMPLE_RATE as f32).round() as usize;
    let len_frames = (dur_s * SAMPLE_RATE as f32).round() as usize;
    let attack_s = 0.014f32;
    let release_s = 0.14f32;
    let pan_l = (0.5 * (1.0 - pan)).clamp(0.0, 1.0).sqrt();
    let pan_r = (0.5 * (1.0 + pan)).clamp(0.0, 1.0).sqrt();

    // (harmonic multiplier, weight, exponential decay rate 1/s)
    let partials: &[(f32, f32, f32)] = &[
        (1.0, 0.72, 1.45),
        (2.0, 0.20, 3.10),
        (3.0, 0.06, 5.60),
        (4.0, 0.02, 8.50),
    ];

    for offset in 0..len_frames {
        let t = offset as f32 / SAMPLE_RATE as f32;
        let attack = if t < attack_s {
            0.5 * (1.0 - (PI * t / attack_s).cos())
        } else {
            1.0
        };
        let remaining = dur_s - t;
        let tail = if remaining < release_s {
            let x = (remaining / release_s).clamp(0.0, 1.0);
            0.5 * (1.0 - (PI * x).cos())
        } else {
            1.0
        };
        let gate = attack * tail;

        let mut sl = 0.0f32;
        let mut sr = 0.0f32;
        for &(mult, weight, decay) in partials {
            let env = gate * (-decay * t).exp() * weight;
            if mult == 1.0 {
                // Subtle stereo chorus on the fundamental for spaciousness.
                sl += (TAU * (freq - 0.30) * t).sin() * env;
                sr += (TAU * (freq + 0.30) * t).sin() * env;
            } else {
                let s = (TAU * freq * mult * t).sin() * env;
                sl += s;
                sr += s;
            }
        }
        let frame = (start_frame + offset) % LOOP_FRAMES;
        left[frame] += sl * amp * pan_l;
        right[frame] += sr * amp * pan_r;
    }
}

/// Adds a gentle sine-squared chord swell that starts and ends at zero.
fn add_pad_swell(
    left: &mut [f32],
    right: &mut [f32],
    start_s: f32,
    dur_s: f32,
    freq: f32,
    amp: f32,
    pan: f32,
) {
    let start_frame = (start_s * SAMPLE_RATE as f32).round() as usize;
    let len_frames = (dur_s * SAMPLE_RATE as f32).round() as usize;
    let pan_l = (0.5 * (1.0 - pan)).clamp(0.0, 1.0).sqrt();
    let pan_r = (0.5 * (1.0 + pan)).clamp(0.0, 1.0).sqrt();

    for offset in 0..len_frames {
        let t = offset as f32 / SAMPLE_RATE as f32;
        let u = (t / dur_s).clamp(0.0, 1.0);
        let env = (PI * u).sin().powi(2);
        let s = ((TAU * freq * t).sin() + 0.14 * (TAU * freq * 2.0 * t).sin()) * amp * env;
        let frame = (start_frame + offset) % LOOP_FRAMES;
        left[frame] += s * pan_l;
        right[frame] += s * pan_r;
    }
}

/// Periodic one-pole low-pass filter: warms up over the tail of the buffer so
/// the filtered loop has no step discontinuity across the boundary.
fn circular_lowpass(buf: &mut [f32], cutoff_hz: f32) {
    if buf.is_empty() {
        return;
    }
    let alpha = 1.0 - (-TAU * cutoff_hz / SAMPLE_RATE as f32).exp();
    let warmup = buf.len().min(SAMPLE_RATE as usize / 4);
    let mut y = 0.0f32;
    for &x in &buf[buf.len() - warmup..] {
        y += alpha * (x - y);
    }
    for sample in buf.iter_mut() {
        y += alpha * (*sample - y);
        *sample = y;
    }
}

fn remove_dc(buf: &mut [f32]) {
    if buf.is_empty() {
        return;
    }
    let mean = buf.iter().map(|&x| f64::from(x)).sum::<f64>() / buf.len() as f64;
    let offset = mean as f32;
    for sample in buf.iter_mut() {
        *sample -= offset;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_seamless_balanced_ringtone() {
        let tone = Ringtone::generate();
        assert_eq!(tone.pcm.len(), LOOP_FRAMES * 2);

        let mut peak = 0i32;
        let mut sum_l = 0.0f64;
        let mut sum_r = 0.0f64;
        let mut sq_l = 0.0f64;
        let mut sq_r = 0.0f64;
        for pair in tone.pcm.chunks_exact(2) {
            let l = f64::from(pair[0]) / 32768.0;
            let r = f64::from(pair[1]) / 32768.0;
            peak = peak
                .max(i32::from(pair[0]).abs())
                .max(i32::from(pair[1]).abs());
            sum_l += l;
            sum_r += r;
            sq_l += l * l;
            sq_r += r * r;
        }
        let n = LOOP_FRAMES as f64;
        let rms_l = (sq_l / n).sqrt();
        let rms_r = (sq_r / n).sqrt();
        let dc_l = (sum_l / n).abs();
        let dc_r = (sum_r / n).abs();

        // Audible, well-normalized, no clipping, balanced stereo, zero DC.
        assert!(peak > 24_000 && peak < 32_000, "peak={peak}");
        assert!(rms_l > 0.08 && rms_l < 0.40, "rms_l={rms_l}");
        assert!(rms_r > 0.08 && rms_r < 0.40, "rms_r={rms_r}");
        assert!((rms_l - rms_r).abs() < 0.03, "L/R imbalance");
        assert!(dc_l < 0.001 && dc_r < 0.001, "dc=({dc_l}, {dc_r})");

        // Loop seam continuity: adjacent samples across the wrap must not click.
        let seam_l = (i32::from(tone.pcm[0]) - i32::from(tone.pcm[tone.pcm.len() - 2])).abs();
        let seam_r = (i32::from(tone.pcm[1]) - i32::from(tone.pcm[tone.pcm.len() - 1])).abs();
        assert!(seam_l < 400 && seam_r < 400, "seam=({seam_l}, {seam_r})");
    }
}
