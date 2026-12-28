pub mod backend;
pub mod engine;
pub mod service;

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use zbus::zvariant::Type;

pub const BUS_NAME: &str = "org.hapticd";
pub const OBJECT_PATH: &str = "/org/hapticd/Haptics";
pub const INTERFACE: &str = "org.hapticd.Haptics1";
pub const MAX_DURATION_MS: u32 = 30_000;
pub const MAX_STEPS: usize = 64;

/// Milliseconds and relative amplitude. Zero amplitude is a pause.
pub type Step = (u32, f64);

/// A named effect the actuator stores itself: its wavetable index and the
/// share of the requested intensity it plays at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Waveform {
    pub index: u16,
    pub scale: f64,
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
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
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
    /// Minimum duration in ms for nonzero steps of udev-tagged devices, by
    /// device ID (for ERM motors that need a spin-up floor).
    #[serde(default)]
    pub min_duration_ms: BTreeMap<String, u32>,
    /// Minimum nonzero intensity (0..=1) for udev-tagged devices, by device ID.
    /// Nonzero step intensities remap linearly into `min_intensity..=1.0`.
    #[serde(default)]
    pub min_intensity: BTreeMap<String, f64>,
}

impl Config {
    /// The hardware's description (the boot image's) under the
    /// administrator's file: each setting the administrator sets wins, and
    /// `effects` merge per device ID.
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
                    "effects" | "min_duration_ms" | "min_intensity",
                    Some(serde_json::Value::Object(base)),
                    serde_json::Value::Object(over),
                ) => base.extend(over),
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
    /// Minimum duration in ms for nonzero steps.
    #[serde(default)]
    pub min_duration_ms: u32,
    /// Minimum nonzero intensity (0..=1); nonzero steps remap linearly into
    /// `min_intensity..=1.0`.
    #[serde(default)]
    pub min_intensity: f64,
}

/// Remaps a nonzero step intensity into `min_intensity..=1.0` while leaving
/// zero pauses untouched.
pub fn scale_intensity(intensity: f64, min_intensity: f64) -> f64 {
    if intensity <= 0.0 || min_intensity <= 0.0 {
        return intensity;
    }
    let floor = min_intensity.clamp(0.0, 1.0);
    floor + intensity * (1.0 - floor)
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
}
