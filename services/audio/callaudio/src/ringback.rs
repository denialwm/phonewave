//! Local outgoing ringback tone synthesis and call-audio mode selection.
//!
//! When an outgoing VoLTE call enters `alerting` (SIP 180 Ringing) without
//! network early media (`org.dmail.Voice1.EarlyMedia` does not include the
//! call), switching the sound card to its `Voice Call` UCM verb blocks the
//! normal playback PCM while the modem carries silence. Instead, `callaudio`
//! stays off `Voice Call` (switching `HiFi` to its `Earpiece` profile when
//! available) and synthesizes a country-appropriate ringback tone selected by
//! the SIM's MCC (defaulting to 425 Hz, 1 s on / 4 s off) until early media
//! arrives or the call connects.

use std::f64::consts::{PI, TAU};

/// Playback sample rate in Hz (matches the phone's AudioReach HiFi PCM).
pub const SAMPLE_RATE: u32 = 48_000;
/// Fade-in / fade-out edge ramp in milliseconds to eliminate clicks.
pub const RAMP_MS: usize = 10;
/// Peak linear amplitude (~-18 dBFS) for comfortable handset playback.
pub const AMPLITUDE: f64 = 0.125;

/// Call record as published by `org.dmail.Voice1.Calls`.
pub type Call = (u8, String, String, String, i64);

/// What `callaudio` should do with the sound card right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioMode {
    /// Normal audio profile (`HiFi`); no voice path and no local ringback.
    Idle,
    /// Outgoing call alerting without early media: synthesize a local ringback
    /// tone over PipeWire (routing `HiFi` to `Earpiece` when the card has one).
    LocalRingback,
    /// Active/held speech or network early media: switch to `Voice Call`.
    VoiceCall,
}

/// Frequency and cadence definition of a national ringback tone.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ToneSpec {
    /// Short human-readable label for logs.
    pub label: &'static str,
    /// Primary sine frequency in Hz.
    pub freq1_hz: f64,
    /// Optional second sine frequency in Hz, summed at equal amplitude.
    pub freq2_hz: Option<f64>,
    /// Repeating `(on_ms, off_ms)` cadence segments forming one full cycle.
    pub cadence_ms: &'static [(usize, usize)],
}

/// ETSI / ITU-T E.180 default (most of Europe and fallback for unknown MCCs):
/// 425 Hz, 1.0 s on / 4.0 s off.
pub const TONE_DEFAULT: ToneSpec = ToneSpec {
    label: "425 Hz (default)",
    freq1_hz: 425.0,
    freq2_hz: None,
    cadence_ms: &[(1_000, 4_000)],
};

/// North American Numbering Plan (US, Canada, Puerto Rico):
/// 440 + 480 Hz, 2.0 s on / 4.0 s off.
pub const TONE_NANP: ToneSpec = ToneSpec {
    label: "440+480 Hz (NANP)",
    freq1_hz: 440.0,
    freq2_hz: Some(480.0),
    cadence_ms: &[(2_000, 4_000)],
};

/// China (MCC 460): 450 Hz, 1.0 s on / 4.0 s off.
pub const TONE_CHINA: ToneSpec = ToneSpec {
    label: "450 Hz (China)",
    freq1_hz: 450.0,
    freq2_hz: None,
    cadence_ms: &[(1_000, 4_000)],
};

/// United Kingdom and Ireland (MCC 234, 235, 272):
/// 400 + 450 Hz, 0.4 s on / 0.2 s off / 0.4 s on / 2.0 s off.
pub const TONE_UK: ToneSpec = ToneSpec {
    label: "400+450 Hz (UK/IE)",
    freq1_hz: 400.0,
    freq2_hz: Some(450.0),
    cadence_ms: &[(400, 200), (400, 2_000)],
};

/// Japan (MCC 440, 441): 400 Hz, 1.0 s on / 2.0 s off.
pub const TONE_JAPAN: ToneSpec = ToneSpec {
    label: "400 Hz (Japan)",
    freq1_hz: 400.0,
    freq2_hz: None,
    cadence_ms: &[(1_000, 2_000)],
};

/// Selects the ringback tone for the SIM's home MCC, falling back to the
/// 425 Hz ITU-T E.180 / European default when unknown.
pub fn tone_for_mcc(mcc: Option<u16>) -> ToneSpec {
    match mcc {
        Some(302 | 310..=316 | 330) => TONE_NANP,
        Some(460) => TONE_CHINA,
        Some(234 | 235 | 272) => TONE_UK,
        Some(440 | 441) => TONE_JAPAN,
        _ => TONE_DEFAULT,
    }
}

/// Decides whether the card should stay idle, synthesize local ringback, or
/// switch to its `Voice Call` profile.
///
/// When `early_media` is `None` (older `dmail` without `Voice1.EarlyMedia`),
/// falls back to the previous behavior of switching to `Voice Call` as soon
/// as an outgoing call dials or alerts.
pub fn desired_mode(calls: &[Call], early_media: Option<&[u8]>) -> AudioMode {
    let is_active = |c: &Call| matches!(c.3.as_str(), "active" | "held");
    if calls.iter().any(is_active) {
        return AudioMode::VoiceCall;
    }

    let is_outgoing_setup = |c: &Call| matches!(c.3.as_str(), "dialing" | "alerting");
    let Some(inband) = early_media else {
        return if calls.iter().any(is_outgoing_setup) {
            AudioMode::VoiceCall
        } else {
            AudioMode::Idle
        };
    };

    let has_early = |c: &Call| is_outgoing_setup(c) && inband.contains(&c.0);
    if calls.iter().any(has_early) {
        return AudioMode::VoiceCall;
    }

    let is_alerting_out = |c: &Call| c.2 == "out" && c.3 == "alerting";
    if calls.iter().any(is_alerting_out) {
        return AudioMode::LocalRingback;
    }

    AudioMode::Idle
}

fn frames_for_ms(ms: usize) -> usize {
    SAMPLE_RATE as usize * ms / 1_000
}

/// Pre-renders the active burst portion of `spec` (mono S16_LE at
/// [`SAMPLE_RATE`] with raised-cosine edge ramps on every tone burst) and
/// returns `(burst_samples, total_cycle_frames)`.
///
/// The trailing silence after the last burst is omitted from the buffer and
/// zero-filled in the real-time PipeWire callback.
pub fn render_tone(spec: ToneSpec) -> (Vec<i16>, usize) {
    let total_ms: usize = spec.cadence_ms.iter().map(|&(on, off)| on + off).sum();
    let trailing_off_ms = spec.cadence_ms.last().map_or(0, |&(_, off)| off);
    let active_ms = total_ms.saturating_sub(trailing_off_ms);

    let active_frames = frames_for_ms(active_ms);
    let cycle_frames = frames_for_ms(total_ms);
    let ramp = frames_for_ms(RAMP_MS);
    let peak = AMPLITUDE * f64::from(i16::MAX);

    let mut out = Vec::with_capacity(active_frames);
    let last_idx = spec.cadence_ms.len().saturating_sub(1);

    for (idx, &(on_ms, off_ms)) in spec.cadence_ms.iter().enumerate() {
        let on_frames = frames_for_ms(on_ms);
        let edge = ramp.min(on_frames / 2);

        for i in 0..on_frames {
            let env = if i < edge {
                0.5 * (1.0 - (PI * i as f64 / edge as f64).cos())
            } else if i >= on_frames - edge {
                let tail = on_frames - 1 - i;
                0.5 * (1.0 - (PI * tail as f64 / edge as f64).cos())
            } else {
                1.0
            };
            let t = i as f64 / f64::from(SAMPLE_RATE);
            let wave = match spec.freq2_hz {
                Some(f2) => 0.5 * ((TAU * spec.freq1_hz * t).sin() + (TAU * f2 * t).sin()),
                None => (TAU * spec.freq1_hz * t).sin(),
            };
            let sample = (wave * env * peak).round();
            out.push(sample.clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16);
        }

        if idx < last_idx {
            out.resize(out.len() + frames_for_ms(off_ms), 0);
        }
    }

    (out, cycle_frames)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(id: u8, dir: &str, state: &str) -> Call {
        (id, "10010".into(), dir.into(), state.into(), 0)
    }

    #[test]
    fn mode_delays_voice_call_until_early_media_or_active() {
        let dialing = [call(1, "out", "dialing")];
        let alerting = [call(1, "out", "alerting")];
        let active = [call(1, "out", "active")];
        let held = [call(1, "out", "held")];
        let incoming = [call(2, "in", "incoming")];

        // No calls or incoming ring: stay on normal profile.
        assert_eq!(desired_mode(&[], Some(&[])), AudioMode::Idle);
        assert_eq!(desired_mode(&incoming, Some(&[])), AudioMode::Idle);

        // Outgoing dialing without early media does not lock Voice Call yet.
        assert_eq!(desired_mode(&dialing, Some(&[])), AudioMode::Idle);

        // SIP 180 alerting without early media plays local ringback.
        assert_eq!(desired_mode(&alerting, Some(&[])), AudioMode::LocalRingback);

        // SIP 183 early media switches immediately to Voice Call.
        assert_eq!(desired_mode(&dialing, Some(&[1])), AudioMode::VoiceCall);
        assert_eq!(desired_mode(&alerting, Some(&[1])), AudioMode::VoiceCall);

        // Active or held always uses Voice Call, even without EarlyMedia entry.
        assert_eq!(desired_mode(&active, Some(&[])), AudioMode::VoiceCall);
        assert_eq!(desired_mode(&held, Some(&[])), AudioMode::VoiceCall);

        // An active call takes precedence over a second alerting call.
        let both = [call(1, "out", "active"), call(2, "out", "alerting")];
        assert_eq!(desired_mode(&both, Some(&[])), AudioMode::VoiceCall);
    }

    #[test]
    fn mode_falls_back_cleanly_without_early_media_property() {
        let dialing = [call(1, "out", "dialing")];
        let alerting = [call(1, "out", "alerting")];
        let incoming = [call(1, "in", "incoming")];

        assert_eq!(desired_mode(&dialing, None), AudioMode::VoiceCall);
        assert_eq!(desired_mode(&alerting, None), AudioMode::VoiceCall);
        assert_eq!(desired_mode(&incoming, None), AudioMode::Idle);
    }

    #[test]
    fn mcc_selects_expected_country_tone_and_defaults_to_425_hz() {
        assert_eq!(tone_for_mcc(None), TONE_DEFAULT);
        assert_eq!(tone_for_mcc(Some(262)), TONE_DEFAULT);
        assert_eq!(tone_for_mcc(Some(310)), TONE_NANP);
        assert_eq!(tone_for_mcc(Some(302)), TONE_NANP);
        assert_eq!(tone_for_mcc(Some(460)), TONE_CHINA);
        assert_eq!(tone_for_mcc(Some(234)), TONE_UK);
        assert_eq!(tone_for_mcc(Some(440)), TONE_JAPAN);
    }

    #[test]
    fn default_tone_is_425_hz_with_1s_on_4s_off_cadence() {
        let (samples, cycle) = render_tone(TONE_DEFAULT);
        assert_eq!(samples.len(), 48_000);
        assert_eq!(cycle, 240_000);

        // Click-free fade-in and fade-out edges.
        assert_eq!(samples[0], 0);
        assert_eq!(*samples.last().unwrap(), 0);

        // Bounded amplitude and near-zero DC offset.
        let max_expected = (AMPLITUDE * f64::from(i16::MAX)).ceil() as i32;
        let peak = samples.iter().map(|&s| i32::from(s).abs()).max().unwrap();
        assert!((max_expected - 3..=max_expected).contains(&peak));
        let mean: f64 = samples.iter().map(|&s| f64::from(s)).sum::<f64>() / samples.len() as f64;
        assert!(mean.abs() < 1.0, "DC offset too high: {mean}");

        // 425 Hz over 0.8 s steady-state window = 340 cycles.
        let rising_crossings = samples[4_800..43_200]
            .windows(2)
            .filter(|w| w[0] <= 0 && w[1] > 0)
            .count();
        assert!(
            (339..=341).contains(&rising_crossings),
            "expected ~340 cycles in 0.8 s for 425 Hz, got {rising_crossings}"
        );
    }

    #[test]
    fn nanp_and_uk_tones_render_expected_durations_and_silences() {
        // US/Canada: 440+480 Hz, 2 s on / 4 s off (6 s cycle).
        let (nanp, nanp_cycle) = render_tone(TONE_NANP);
        assert_eq!(nanp.len(), 96_000);
        assert_eq!(nanp_cycle, 288_000);
        assert_eq!(nanp[0], 0);
        assert_eq!(*nanp.last().unwrap(), 0);
        let max_expected = (AMPLITUDE * f64::from(i16::MAX)).ceil() as i32;
        let nanp_peak = nanp.iter().map(|&s| i32::from(s).abs()).max().unwrap();
        assert!(nanp_peak <= max_expected && nanp_peak > max_expected / 2);

        // UK/IE: 0.4 s on / 0.2 s off / 0.4 s on / 2.0 s off (3 s cycle).
        let (uk, uk_cycle) = render_tone(TONE_UK);
        assert_eq!(uk.len(), 48_000);
        assert_eq!(uk_cycle, 144_000);
        let burst1_end = frames_for_ms(400);
        let gap_end = frames_for_ms(600);
        assert!(uk[burst1_end..gap_end].iter().all(|&s| s == 0));
        assert!(uk[frames_for_ms(100)..frames_for_ms(300)].iter().any(|&s| s != 0));
        assert!(uk[frames_for_ms(700)..frames_for_ms(900)].iter().any(|&s| s != 0));
    }

    #[test]
    fn china_tone_is_450_hz_with_1s_on_4s_off_cadence() {
        let (samples, cycle) = render_tone(TONE_CHINA);
        assert_eq!(samples.len(), 48_000);
        assert_eq!(cycle, 240_000);

        // 450 Hz over 0.8 s steady-state window = 360 cycles.
        let rising_crossings = samples[4_800..43_200]
            .windows(2)
            .filter(|w| w[0] <= 0 && w[1] > 0)
            .count();
        assert!(
            (359..=361).contains(&rising_crossings),
            "expected ~360 cycles in 0.8 s for 450 Hz, got {rising_crossings}"
        );
    }
}
