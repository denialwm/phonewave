pub mod backend;
pub mod engine;
pub mod service;

use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::Read,
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    time::Duration,
};
use zbus::zvariant::Type;

pub const BUS_NAME: &str = "org.hapticd";
pub const OBJECT_PATH: &str = "/org/hapticd/Haptics";
pub const INTERFACE: &str = "org.hapticd.Haptics1";
pub const MAX_DURATION_MS: u32 = 30_000;
pub const MAX_STEPS: usize = 64;
/// Maximum number of signed 8-bit PCM samples accepted by hapticd (~1 s at
/// 48 kHz, within qcom-spmi-haptics's 49,152-sample `CUSTOM_DATA_MAX_LEN`).
pub const MAX_PCM_SAMPLES: usize = 48_000;
pub const MAX_PCM_VMAX_MV: u16 = 10_000;
/// Voltage step floor enforced by qcom-spmi-haptics when scaling `vmax_mv > 0`.
pub const MIN_PCM_VMAX_MV: u32 = 50;
/// Maximum number of trailing zero samples kept for a clean ramp-down.
pub const PCM_TRAILING_SILENCE_KEEP: usize = 4;

/// Milliseconds and relative amplitude. Zero amplitude is a pause.
pub type Step = (u32, f64);

/// A named effect the actuator stores itself: its wavetable index and the
/// share of the requested intensity it plays at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Waveform {
    pub index: u16,
    pub scale: f64,
}

fn default_scale() -> f64 {
    1.0
}

pub fn valid_effect_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Maps a supported PCM playback rate in Hz to the `qcom-spmi-haptics`
/// `FF_CUSTOM` `play_rate` enum code.
pub fn pcm_play_rate_code(rate_hz: u32) -> Result<u8, String> {
    match rate_hz {
        8_000 => Ok(8),
        16_000 => Ok(9),
        24_000 => Ok(10),
        32_000 => Ok(11),
        44_100 => Ok(12),
        48_000 => Ok(13),
        _ => Err(format!("unsupported PCM sample rate {rate_hz} Hz")),
    }
}

/// Configuration for a named effect loaded from an external signed 8-bit PCM
/// FIFO waveform file.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PcmEffectConfig {
    pub path: PathBuf,
    pub rate_hz: u32,
    #[serde(default)]
    pub vmax_mv: u16,
    #[serde(default = "default_scale")]
    pub scale: f64,
}

impl PcmEffectConfig {
    /// Validates the effect name and configuration fields, returning the
    /// `play_rate` protocol code on success.
    pub fn validate(&self, name: &str) -> Result<u8, String> {
        if !valid_effect_name(name) {
            return Err(format!("invalid PCM effect name {name:?}"));
        }
        if !self.path.is_absolute() {
            return Err(format!(
                "PCM effect {name:?}: path {:?} must be absolute",
                self.path
            ));
        }
        let play_rate = pcm_play_rate_code(self.rate_hz)?;
        if self.vmax_mv > MAX_PCM_VMAX_MV {
            return Err(format!(
                "PCM effect {name:?}: vmax_mv {} exceeds {MAX_PCM_VMAX_MV}",
                self.vmax_mv
            ));
        }
        if !self.scale.is_finite() || !(self.scale > 0.0 && self.scale <= 1.0) {
            return Err(format!(
                "PCM effect {name:?}: scale {} must be finite, within (0, 1]",
                self.scale
            ));
        }
        Ok(play_rate)
    }
}

/// A validated and silence-trimmed signed 8-bit PCM FIFO waveform ready to
/// upload via `FF_PERIODIC` + `FF_CUSTOM`.
#[derive(Clone, Debug, PartialEq)]
pub struct PcmWaveform {
    pub play_rate: u8,
    pub rate_hz: u32,
    pub vmax_mv: u16,
    pub scale: f64,
    pub samples: Vec<i8>,
}

impl PcmWaveform {
    pub fn duration(&self) -> Duration {
        let nanos = (self.samples.len() as u128 * 1_000_000_000)
            .div_ceil(u128::from(self.rate_hz));
        Duration::from_nanos(nanos as u64)
    }
}

/// Trims leading zeros and keeps at most `PCM_TRAILING_SILENCE_KEEP` trailing
/// zero samples. Returns an empty slice when all samples are zero.
pub fn trim_pcm_silence(raw: &[i8]) -> &[i8] {
    let Some(first) = raw.iter().position(|&s| s != 0) else {
        return &[];
    };
    let last = raw.iter().rposition(|&s| s != 0).unwrap();
    let end = (last + 1 + PCM_TRAILING_SILENCE_KEEP).min(raw.len());
    &raw[first..end]
}

/// Reads and trims a validated `PcmEffectConfig`'s PCM file using a strict
/// `MAX_PCM_SAMPLES + 1` byte read bound.
pub fn read_pcm_waveform(cfg: &PcmEffectConfig, play_rate: u8) -> Result<PcmWaveform, String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&cfg.path)
        .map_err(|e| format!("{:?}: {e}", cfg.path))?;
    let meta = file.metadata().map_err(|e| format!("{:?}: {e}", cfg.path))?;
    if !meta.is_file() {
        return Err(format!("{:?}: PCM path is not a regular file", cfg.path));
    }
    let mut bytes = Vec::new();
    file.take((MAX_PCM_SAMPLES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("{:?}: {e}", cfg.path))?;
    if bytes.is_empty() {
        return Err(format!("{:?}: PCM file is empty", cfg.path));
    }
    if bytes.len() > MAX_PCM_SAMPLES {
        return Err(format!(
            "{:?}: PCM file exceeds {MAX_PCM_SAMPLES} samples",
            cfg.path
        ));
    }
    let raw: Vec<i8> = bytes.into_iter().map(|b| b as i8).collect();
    let trimmed = trim_pcm_silence(&raw);
    if trimmed.is_empty() {
        return Err(format!("{:?}: PCM file contains only silence", cfg.path));
    }
    Ok(PcmWaveform {
        play_rate,
        rate_hz: cfg.rate_hz,
        vmax_mv: cfg.vmax_mv,
        scale: cfg.scale,
        samples: trimmed.to_vec(),
    })
}

/// Validates `cfg` for `name` and loads its trimmed signed 8-bit PCM waveform.
pub fn load_pcm_waveform(name: &str, cfg: &PcmEffectConfig) -> Result<PcmWaveform, String> {
    let play_rate = cfg.validate(name)?;
    read_pcm_waveform(cfg, play_rate)
}

/// Encodes `[play_rate, vmax_mv, s8_pcm...]` for `FF_PERIODIC` + `FF_CUSTOM`,
/// applying `intensity` directly because the kernel ignores `magnitude` for
/// FIFO streams. Returns `None` for empty/oversized inputs or zero intensity.
pub fn encode_pcm_custom_data(
    play_rate: u8,
    vmax_mv: u16,
    samples: &[i8],
    intensity: f64,
) -> Option<Vec<i16>> {
    if samples.is_empty()
        || samples.len() > MAX_PCM_SAMPLES
        || !intensity.is_finite()
        || intensity <= 0.0
    {
        return None;
    }
    let intensity = intensity.min(1.0);
    let mut data = Vec::with_capacity(2 + samples.len());
    data.push(i16::from(play_rate));
    if vmax_mv > 0 {
        let scaled = (f64::from(vmax_mv) * intensity).round() as u32;
        let clamped = scaled.clamp(MIN_PCM_VMAX_MV, i16::MAX as u32) as i16;
        data.push(clamped);
        data.extend(samples.iter().map(|&s| i16::from(s)));
    } else {
        data.push(0);
        if intensity < 1.0 {
            data.extend(
                samples
                    .iter()
                    .map(|&s| (f64::from(s) * intensity).round().clamp(-128.0, 127.0) as i16),
            );
        } else {
            data.extend(samples.iter().map(|&s| i16::from(s)));
        }
    }
    Some(data)
}

/// Effect names to waveforms, from `name=index[@scale]` words, as in
/// `click=2@0.7 heavy-click=2 texture-tick=9@0.5`.
pub fn parse_effects(text: &str) -> Result<BTreeMap<String, Waveform>, String> {
    let mut effects = BTreeMap::new();
    for word in text.split_whitespace() {
        let error = || format!("effect {word:?}: expected name=index[@scale]");
        let (name, value) = word.split_once('=').ok_or_else(error)?;
        let (index, scale) = value.split_once('@').unwrap_or((value, "1"));
        let index: u16 = index.parse().map_err(|_| error())?;
        let scale: f64 = scale.parse().map_err(|_| error())?;
        if !valid_effect_name(name)
            || index == 0
            || index > i16::MAX as u16
            || !(scale > 0.0 && scale <= 1.0)
            || effects
                .insert(name.to_owned(), Waveform { index, scale })
                .is_some()
        {
            return Err(error());
        }
    }
    Ok(effects)
}

#[derive(Clone, Debug, Deserialize, Serialize, Type, PartialEq)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub backend: String,
    pub intensity: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub default_device: String,
    /// Additional callers for headless systems. Root and active local sessions
    /// are already authorized; never accept a UID supplied by a bus client.
    #[serde(default)]
    pub allow_uids: Vec<u32>,
    #[serde(default)]
    pub devices: Vec<DeviceConfig>,
    /// Stored effects of udev-tagged devices, by device ID, as
    /// `parse_effects` reads them.
    #[serde(default)]
    pub effects: BTreeMap<String, String>,
    /// External signed 8-bit PCM FIFO waveforms of udev-tagged devices,
    /// grouped by device ID and then effect name.
    #[serde(default)]
    pub pcm_effects: BTreeMap<String, BTreeMap<String, PcmEffectConfig>>,
    /// Minimum duration in ms for nonzero steps of udev-tagged devices, by
    /// device ID (for ERM motors that need a spin-up floor).
    #[serde(default)]
    pub min_duration_ms: BTreeMap<String, u32>,
}

impl Config {
    /// The hardware's description (the boot image's) under the
    /// administrator's file: each setting the administrator sets wins,
    /// `effects` and `min_duration_ms` merge per device ID, and `pcm_effects`
    /// merge per device ID and then per effect name.
    pub fn merged(hardware: Option<&str>, admin: Option<&str>) -> Result<Self, String> {
        let parse =
            |text: Option<&str>| -> Result<serde_json::Map<String, serde_json::Value>, String> {
                match text {
                    None => Ok(Default::default()),
                    Some(text) => match serde_json::from_str(text).map_err(|e| e.to_string())? {
                        serde_json::Value::Object(map) => Ok(map),
                        _ => Err("configuration must be a JSON object".into()),
                    },
                }
            };
        let mut config = parse(hardware)?;
        for (key, value) in parse(admin)? {
            match (key.as_str(), config.get_mut(&key), value) {
                (
                    "effects" | "min_duration_ms",
                    Some(serde_json::Value::Object(base)),
                    serde_json::Value::Object(over),
                ) => base.extend(over),
                (
                    "pcm_effects",
                    Some(serde_json::Value::Object(base)),
                    serde_json::Value::Object(over),
                ) => {
                    for (dev, entry) in over {
                        match (base.get_mut(&dev), entry) {
                            (
                                Some(serde_json::Value::Object(base_effects)),
                                serde_json::Value::Object(over_effects),
                            ) => base_effects.extend(over_effects),
                            (_, entry) => {
                                base.insert(dev, entry);
                            }
                        }
                    }
                }
                (_, _, value) => {
                    config.insert(key, value);
                }
            }
        }
        serde_json::from_value(serde_json::Value::Object(config)).map_err(|e| e.to_string())
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceConfig {
    pub id: String,
    pub backend: String,
    pub path: std::path::PathBuf,
    #[serde(default)]
    pub gain: Option<String>,
    #[serde(default)]
    pub gain_max: Option<u32>,
    /// Stored effects, as `parse_effects` reads them; evdev devices only.
    #[serde(default)]
    pub effects: Option<String>,
    /// External signed 8-bit PCM FIFO waveforms; evdev devices with
    /// `FF_PERIODIC` + `FF_CUSTOM` only.
    #[serde(default)]
    pub pcm_effects: BTreeMap<String, PcmEffectConfig>,
    /// Minimum duration in ms for nonzero steps.
    #[serde(default)]
    pub min_duration_ms: u32,
}

pub fn validate_pattern(steps: &[Step]) -> Result<(), String> {
    if steps.is_empty() || steps.len() > MAX_STEPS {
        return Err(format!("a pattern requires 1..={MAX_STEPS} steps"));
    }
    let mut total = 0u64;
    for &(duration, intensity) in steps {
        if duration == 0 || !intensity.is_finite() || !(0.0..=1.0).contains(&intensity) {
            return Err(
                "duration must be positive and intensity must be finite, within 0..=1".into(),
            );
        }
        total += u64::from(duration);
    }
    if total > u64::from(MAX_DURATION_MS) {
        return Err(format!("a pattern may last at most {MAX_DURATION_MS} ms"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounds_reject_invalid_or_unbounded_requests() {
        for pattern in [
            vec![],
            vec![(0, 1.0)],
            vec![(1, f64::NAN)],
            vec![(1, f64::INFINITY)],
            vec![(1, -0.1)],
            vec![(1, 1.1)],
            vec![(u32::MAX, 1.0)],
            vec![(1, 0.5); 65],
            vec![(20_000, 1.0), (20_000, 0.0)],
        ] {
            assert!(validate_pattern(&pattern).is_err(), "{pattern:?}");
        }
        assert!(validate_pattern(&[(10, 0.5), (50, 0.0), (10, 1.0)]).is_ok());
    }
    #[test]
    fn effects_parse_and_reject_malformed_words() {
        let effects = parse_effects(" click=2@0.7  heavy-click=2\ttexture-tick=9@0.5 ").unwrap();
        assert_eq!(
            effects["click"],
            Waveform {
                index: 2,
                scale: 0.7
            }
        );
        assert_eq!(
            effects["heavy-click"],
            Waveform {
                index: 2,
                scale: 1.0
            }
        );
        assert_eq!(effects.len(), 3);
        assert!(parse_effects("").unwrap().is_empty());
        for bad in [
            "click",
            "click=",
            "=2",
            "click=0",
            "click=40000",
            "click=2@0",
            "click=2@1.5",
            "click=2@nan",
            "Click=2",
            "click=2 click=3",
            "click=x",
        ] {
            assert!(parse_effects(bad).is_err(), "{bad}");
        }
    }
    #[test]
    fn administrator_settings_override_the_hardware_description() {
        let hardware = r#"{"default_device":"a","effects":{"builtin":"click=2","b":"tick=9"}}"#;
        let admin = r#"{"default_device":"builtin","effects":{"b":"thud=4"}}"#;
        let config = Config::merged(Some(hardware), Some(admin)).unwrap();
        assert_eq!(config.default_device, "builtin");
        assert_eq!(config.effects["builtin"], "click=2");
        assert_eq!(config.effects["b"], "thud=4");
        let config = Config::merged(None, None).unwrap();
        assert!(config.effects.is_empty() && config.devices.is_empty());
        assert!(Config::merged(Some("[]"), None).is_err());
        assert!(Config::merged(None, Some(r#"{"unknown":1}"#)).is_err());
    }
    #[test]
    fn pcm_config_merges_per_device_and_effect_and_rejects_unknown_fields() {
        let hardware = r#"{
            "pcm_effects": {
                "builtin": {
                    "click": {"path": "/run/fw/click.bin", "rate_hz": 24000, "vmax_mv": 1800, "scale": 0.9},
                    "tick": {"path": "/run/fw/tick.bin", "rate_hz": 24000}
                }
            }
        }"#;
        let admin = r#"{
            "pcm_effects": {
                "builtin": {
                    "click": {"path": "/etc/fw/click.bin", "rate_hz": 48000, "vmax_mv": 2000},
                    "pop": {"path": "/etc/fw/pop.bin", "rate_hz": 16000}
                },
                "extra": {
                    "thud": {"path": "/etc/fw/thud.bin", "rate_hz": 8000}
                }
            }
        }"#;
        let config = Config::merged(Some(hardware), Some(admin)).unwrap();
        assert_eq!(config.pcm_effects["builtin"].len(), 3);
        assert_eq!(
            config.pcm_effects["builtin"]["click"].path,
            PathBuf::from("/etc/fw/click.bin")
        );
        assert_eq!(config.pcm_effects["builtin"]["click"].rate_hz, 48_000);
        assert_eq!(config.pcm_effects["builtin"]["click"].vmax_mv, 2000);
        assert_eq!(config.pcm_effects["builtin"]["click"].scale, 1.0);
        assert_eq!(config.pcm_effects["builtin"]["tick"].rate_hz, 24_000);
        assert_eq!(config.pcm_effects["builtin"]["tick"].vmax_mv, 0);
        assert_eq!(config.pcm_effects["builtin"]["pop"].rate_hz, 16_000);
        assert_eq!(config.pcm_effects["extra"]["thud"].rate_hz, 8_000);

        assert!(
            Config::merged(
                None,
                Some(r#"{"pcm_effects":{"builtin":{"click":{"path":"/a","rate_hz":24000,"extra":1}}}}"#)
            )
            .is_err()
        );
    }
    #[test]
    fn pcm_rate_codes_and_config_validation() {
        for (hz, code) in [
            (8_000, 8),
            (16_000, 9),
            (24_000, 10),
            (32_000, 11),
            (44_100, 12),
            (48_000, 13),
        ] {
            assert_eq!(pcm_play_rate_code(hz), Ok(code));
        }
        for bad in [0, 12_000, 22_050, 96_000] {
            assert!(pcm_play_rate_code(bad).is_err(), "{bad}");
        }

        let base = PcmEffectConfig {
            path: PathBuf::from("/tmp/wave.bin"),
            rate_hz: 24_000,
            vmax_mv: 1800,
            scale: 0.8,
        };
        assert_eq!(base.validate("heavy-click"), Ok(10));
        assert!(base.validate("").is_err());
        assert!(base.validate("Click").is_err());
        assert!(base.validate("bad_name").is_err());
        assert!(
            PcmEffectConfig {
                path: PathBuf::from("relative/wave.bin"),
                ..base.clone()
            }
            .validate("click")
            .is_err()
        );
        assert!(
            PcmEffectConfig {
                rate_hz: 11_025,
                ..base.clone()
            }
            .validate("click")
            .is_err()
        );
        assert!(
            PcmEffectConfig {
                vmax_mv: MAX_PCM_VMAX_MV + 1,
                ..base.clone()
            }
            .validate("click")
            .is_err()
        );
        for bad_scale in [0.0, -0.5, 1.01, f64::NAN, f64::INFINITY] {
            assert!(
                PcmEffectConfig {
                    scale: bad_scale,
                    ..base.clone()
                }
                .validate("click")
                .is_err(),
                "{bad_scale}"
            );
        }
    }
    #[test]
    fn pcm_silence_trimming_and_bounded_loading() {
        assert_eq!(trim_pcm_silence(&[]), &[] as &[i8]);
        assert_eq!(trim_pcm_silence(&[0, 0, 0, 0, 0]), &[] as &[i8]);
        assert_eq!(
            trim_pcm_silence(&[0, 0, 12, -34, 0, 0, 0, 0, 0, 0, 0]),
            &[12, -34, 0, 0, 0, 0]
        );
        assert_eq!(trim_pcm_silence(&[0, 5, 0, 0]), &[5, 0, 0]);
        assert_eq!(trim_pcm_silence(&[1, -2, 3]), &[1, -2, 3]);

        let dir = std::env::temp_dir().join(format!("hapticd-pcm-lib-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        // Synthetic sine wave with leading and trailing silence.
        let mut raw = vec![0i8; 10];
        for i in 0..64 {
            let phase = (i as f64) * std::f64::consts::TAU / 16.0;
            raw.push((phase.sin() * 100.0).round() as i8);
        }
        raw.extend(std::iter::repeat_n(0i8, 12));
        let sine_path = dir.join("sine.bin");
        std::fs::write(&sine_path, raw.iter().map(|&s| s as u8).collect::<Vec<_>>()).unwrap();
        let cfg = PcmEffectConfig {
            path: sine_path,
            rate_hz: 24_000,
            vmax_mv: 1800,
            scale: 0.9,
        };
        let wf = load_pcm_waveform("click", &cfg).unwrap();
        assert_eq!(wf.play_rate, 10);
        assert_eq!(wf.samples.len(), trim_pcm_silence(&raw).len());
        // i=0 gives sin(0) == 0, so trimming starts at raw[11].
        assert_eq!(wf.samples.first().copied(), Some(raw[11]));
        assert_eq!(&wf.samples[wf.samples.len() - 4..], &[0, 0, 0, 0]);

        // Empty file rejected.
        let empty_path = dir.join("empty.bin");
        std::fs::write(&empty_path, []).unwrap();
        assert!(
            load_pcm_waveform(
                "empty",
                &PcmEffectConfig {
                    path: empty_path,
                    ..cfg.clone()
                }
            )
            .is_err()
        );

        // Silence-only file rejected.
        let silent_path = dir.join("silent.bin");
        std::fs::write(&silent_path, [0u8; 32]).unwrap();
        assert!(
            load_pcm_waveform(
                "silent",
                &PcmEffectConfig {
                    path: silent_path,
                    ..cfg.clone()
                }
            )
            .is_err()
        );

        // Exactly MAX_PCM_SAMPLES accepted; +1 byte rejected.
        let exact_path = dir.join("exact.bin");
        std::fs::write(&exact_path, vec![10u8; MAX_PCM_SAMPLES]).unwrap();
        let exact = load_pcm_waveform(
            "exact",
            &PcmEffectConfig {
                path: exact_path,
                ..cfg.clone()
            },
        )
        .unwrap();
        assert_eq!(exact.samples.len(), MAX_PCM_SAMPLES);
        assert_eq!(exact.duration(), Duration::from_secs(2));

        let too_big_path = dir.join("too-big.bin");
        std::fs::write(&too_big_path, vec![10u8; MAX_PCM_SAMPLES + 1]).unwrap();
        assert!(
            load_pcm_waveform(
                "big",
                &PcmEffectConfig {
                    path: too_big_path,
                    ..cfg.clone()
                }
            )
            .is_err()
        );

        // Directory (non-regular file) is rejected without blocking.
        assert!(
            load_pcm_waveform(
                "dir",
                &PcmEffectConfig {
                    path: dir.clone(),
                    ..cfg.clone()
                }
            )
            .is_err()
        );

        // Missing file returns an error.
        assert!(
            load_pcm_waveform(
                "missing",
                &PcmEffectConfig {
                    path: dir.join("does-not-exist.bin"),
                    ..cfg
                }
            )
            .is_err()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn pcm_custom_data_scales_vmax_or_samples() {
        let samples = [-128i8, -64, 0, 64, 127];

        // vmax_mv > 0: scale voltage and keep raw signed 8-bit samples intact.
        let buf = encode_pcm_custom_data(10, 2000, &samples, 0.5).unwrap();
        assert_eq!(buf, vec![10, 1000, -128, -64, 0, 64, 127]);

        // Tiny positive intensity clamps scaled vmax_mv up to MIN_PCM_VMAX_MV (50).
        let buf_floor = encode_pcm_custom_data(10, 1000, &samples, 0.01).unwrap();
        assert_eq!(buf_floor[0], 10);
        assert_eq!(buf_floor[1], 50);
        assert_eq!(&buf_floor[2..], &[-128, -64, 0, 64, 127]);

        // vmax_mv == 0: custom_data[1] stays 0, samples scale linearly.
        let buf_scaled = encode_pcm_custom_data(13, 0, &samples, 0.5).unwrap();
        assert_eq!(buf_scaled, vec![13, 0, -64, -32, 0, 32, 64]);

        let buf_unity = encode_pcm_custom_data(13, 0, &samples, 1.0).unwrap();
        assert_eq!(buf_unity, vec![13, 0, -128, -64, 0, 64, 127]);

        // Zero/invalid intensity, empty, or oversized slices return None.
        assert_eq!(encode_pcm_custom_data(10, 2000, &samples, 0.0), None);
        assert_eq!(encode_pcm_custom_data(10, 2000, &samples, -0.1), None);
        assert_eq!(encode_pcm_custom_data(10, 2000, &samples, f64::NAN), None);
        assert_eq!(encode_pcm_custom_data(10, 2000, &[], 1.0), None);
        let max_buf = encode_pcm_custom_data(10, 2000, &vec![1i8; MAX_PCM_SAMPLES], 1.0).unwrap();
        assert_eq!(max_buf.len(), MAX_PCM_SAMPLES + 2);
        assert_eq!(
            encode_pcm_custom_data(10, 2000, &vec![1i8; MAX_PCM_SAMPLES + 1], 1.0),
            None
        );
    }
}
