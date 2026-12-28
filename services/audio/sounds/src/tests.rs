use super::*;
use crate::SAMPLE_RATE;
use crate::loudness::loudest;

struct Measured {
    seconds: f32,
    peak: f32,
    left: Vec<f32>,
    right: Vec<f32>,
}

fn measured(pcm: &[i16]) -> Measured {
    let side = |first: usize| -> Vec<f32> {
        pcm.iter()
            .skip(first)
            .step_by(2)
            .map(|&x| f32::from(x) / 32768.0)
            .collect()
    };
    Measured {
        seconds: pcm.len() as f32 / 2.0 / SAMPLE_RATE as f32,
        peak: pcm
            .iter()
            .fold(0.0, |peak, &x| peak.max(f32::from(x).abs() / 32768.0)),
        left: side(0),
        right: side(1),
    }
}

fn rms(side: &[f32]) -> f32 {
    (side.iter().map(|x| x * x).sum::<f32>() / side.len() as f32).sqrt()
}

/// How far a sample is from the line through the two before it: a click
/// stands out of the music around it.
fn jerk(side: &[f32], at: usize) -> f32 {
    let n = side.len();
    (side[at] - 2.0 * side[(at + n - 1) % n] + side[(at + n - 2) % n]).abs()
}

fn check_common(name: &str, tone: &Measured) {
    println!(
        "{name:>14}  {:5.2} s  peak {:.3}  rms {:.3} {:.3}  whole {:6.2} LUFS  moment {:6.2} LUFS",
        tone.seconds,
        tone.peak,
        rms(&tone.left),
        rms(&tone.right),
        loudest(&tone.left, &tone.right, f32::MAX),
        loudest(&tone.left, &tone.right, 0.4),
    );
    assert!(tone.peak > 0.2 && tone.peak < 0.96, "{name}: peak");
    for side in [&tone.left, &tone.right] {
        let mean = side.iter().sum::<f32>() / side.len() as f32;
        assert!(mean.abs() < 0.001, "{name}: offset {mean}");
    }
    let (left, right) = (rms(&tone.left), rms(&tone.right));
    assert!(
        (left / right).ln().abs() < 0.25,
        "{name}: to one side, {left} {right}"
    );
}

/// The first sample follows the last as any other follows the one before.
fn check_seam(name: &str, tone: &Measured) {
    for side in [&tone.left, &tone.right] {
        let usual = (2..side.len()).map(|i| jerk(side, i)).fold(0.0, f32::max);
        let seam = jerk(side, 0).max(jerk(side, 1));
        assert!(
            seam <= usual * 0.5 + 0.002,
            "{name}: seam {seam}, music {usual}"
        );
    }
}

#[test]
fn ringtones_loop_and_are_equally_loud() {
    for (name, make) in RINGTONES {
        let tone = measured(&make());
        check_common(name, &tone);
        check_seam(name, &tone);
        assert!((4.0..=13.0).contains(&tone.seconds), "{name}: length");
        let loudness = loudest(&tone.left, &tone.right, f32::MAX);
        assert!(
            (loudness - ringtones::LOUDNESS).abs() < 1.6,
            "{name}: {loudness} LUFS"
        );
    }
}

#[test]
fn alarms_loop_and_are_about_as_loud() {
    for (name, make) in ALARMS {
        let tone = measured(&make());
        check_common(name, &tone);
        check_seam(name, &tone);
        assert!((2.0..=20.0).contains(&tone.seconds), "{name}: length");
    }
    let horizon = measured(&alarms::horizon());
    let loudness = loudest(&horizon.left, &horizon.right, f32::MAX);
    assert!((loudness - alarms::LOUDNESS).abs() < 0.1, "{loudness} LUFS");
}

#[test]
fn notifications_are_short_equally_loud_and_end_in_silence() {
    for (name, make) in NOTIFICATIONS {
        let tone = measured(&make());
        check_common(name, &tone);
        assert!((0.4..=2.0).contains(&tone.seconds), "{name}: length");
        let loudness = loudest(&tone.left, &tone.right, 0.4);
        assert!(
            (loudness - notifications::LOUDNESS).abs() < 0.1,
            "{name}: {loudness} LUFS"
        );
        for side in [&tone.left, &tone.right] {
            assert!(side[0].abs() < 0.001, "{name}: starts with a click");
            let end = rms(&side[side.len() - 480..]);
            assert!(end < 0.001, "{name}: cut off, {end}");
        }
    }
}

#[test]
fn a_name_is_one_tone_and_the_defaults_come_first() {
    let mut names: Vec<&str> = Kind::ALL.into_iter().flat_map(Kind::tones).collect();
    // What deniald, Settings and the Messages notifier call them.
    assert_eq!(Kind::Ringtones.tones().next(), Some("Denial"));
    assert_eq!(names[RINGTONES.len()..][..2], ["Message", "Notification"]);
    assert_eq!(Kind::Alarms.tones().next(), Some("Dawn"));
    let count = names.len();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), count);
    assert!(make("Knock").is_some() && make("knock").is_none());
}
