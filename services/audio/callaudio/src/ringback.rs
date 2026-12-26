//! Local outgoing ringback tone synthesis and call-audio mode selection.
//!
//! When an outgoing VoLTE call enters `alerting` (SIP 180 Ringing) without
//! network early media (`org.dmail.Voice1.EarlyMedia` does not include the
//! call), switching the sound card to its `Voice Call` UCM verb blocks the
//! normal playback PCM while the modem carries silence. Instead, `callaudio`
//! stays on the normal profile and synthesizes a standard 450 Hz ringback tone
//! (1.0 s on, 4.0 s off — ITU-T E.180 / China national standard) until early
//! media arrives or the call connects.

use std::f64::consts::{PI, TAU};

/// Playback sample rate in Hz (matches the phone's AudioReach HiFi PCM).
pub const SAMPLE_RATE: u32 = 48_000;
/// Fundamental ringback frequency in Hz (China / ITU-T E.180).
pub const TONE_HZ: f64 = 450.0;
/// Active tone duration per cadence cycle, in milliseconds.
pub const ON_MS: usize = 1_000;
/// Silent interval per cadence cycle, in milliseconds.
pub const OFF_MS: usize = 4_000;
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
    /// Outgoing call alerting without early media: stay on the normal profile
    /// and synthesize a local 450 Hz ringback tone over PipeWire.
    LocalRingback,
    /// Active/held speech or network early media: switch to `Voice Call`.
    VoiceCall,
}

/// Frames in one active tone burst (1.0 s at 48 kHz = 48,000 frames).
pub const fn burst_frames() -> usize {
    SAMPLE_RATE as usize * ON_MS / 1_000
}

/// Total frames in one complete cadence cycle (1.0 s on + 4.0 s off = 5.0 s).
pub const fn cycle_frames() -> usize {
    SAMPLE_RATE as usize * (ON_MS + OFF_MS) / 1_000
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

/// Pre-renders one 450 Hz 1.0 s mono S16_LE tone burst with raised-cosine
/// edge ramps so the real-time PipeWire callback only copies samples.
pub fn burst_samples() -> Vec<i16> {
    let total = burst_frames();
    let ramp = SAMPLE_RATE as usize * RAMP_MS / 1_000;
    let peak = AMPLITUDE * f64::from(i16::MAX);
    let mut out = Vec::with_capacity(total);

    for i in 0..total {
        let env = if i < ramp {
            0.5 * (1.0 - (PI * i as f64 / ramp as f64).cos())
        } else if i >= total - ramp {
            let tail = total - 1 - i;
            0.5 * (1.0 - (PI * tail as f64 / ramp as f64).cos())
        } else {
            1.0
        };
        let phase = TAU * TONE_HZ * i as f64 / f64::from(SAMPLE_RATE);
        let sample = (phase.sin() * env * peak).round();
        out.push(sample.clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16);
    }

    out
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

        // SIP 180 alerting without early media plays local 450 Hz ringback.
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
    fn ringback_burst_is_450_hz_with_1s_on_4s_off_cadence() {
        assert_eq!(burst_frames(), 48_000);
        assert_eq!(cycle_frames(), 240_000);

        let samples = burst_samples();
        assert_eq!(samples.len(), 48_000);

        // Click-free fade-in and fade-out edges.
        assert_eq!(samples[0], 0);
        assert_eq!(*samples.last().unwrap(), 0);

        // Bounded amplitude and near-zero DC offset.
        let max_expected = (AMPLITUDE * f64::from(i16::MAX)).ceil() as i32;
        let peak = samples.iter().map(|&s| i32::from(s).abs()).max().unwrap();
        assert!((max_expected - 3..=max_expected).contains(&peak));
        let mean: f64 = samples.iter().map(|&s| f64::from(s)).sum::<f64>() / samples.len() as f64;
        assert!(mean.abs() < 1.0, "DC offset too high: {mean}");

        // Verify 450 Hz fundamental via positive-going zero crossings across
        // the middle 0.8 s steady-state window (exact expectation: 360 cycles).
        let start = 4_800;
        let end = 43_200;
        let rising_crossings = samples[start..end]
            .windows(2)
            .filter(|w| w[0] <= 0 && w[1] > 0)
            .count();
        assert!(
            (359..=361).contains(&rising_crossings),
            "expected ~360 cycles in 0.8 s for 450 Hz, got {rising_crossings}"
        );
    }
}
