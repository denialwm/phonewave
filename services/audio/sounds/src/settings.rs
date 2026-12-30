//! How loud each sound is, from Denial's settings.

use std::path::PathBuf;
use std::time::SystemTime;

use serde_json::Value;

use crate::player::Role;

/// An alarm is never quieter: 0 would be an alarm that wakes nobody.
pub const ALARM_LEAST: f64 = 0.15;

impl Role {
    /// Its volume's key under `sound`, and what it is when nothing is set.
    fn volume_key(self) -> (&'static str, f64) {
        match self {
            Role::Ringtone => ("ringVolume", 0.8),
            Role::Notification => ("notificationVolume", 0.6),
            Role::Alarm => ("alarmVolume", 0.8),
        }
    }

    /// Its volume in Denial's settings `document`, 0 to 1. In silent mode
    /// (`sound.silent`) only alarms sound.
    pub fn volume(self, document: &Value) -> f64 {
        if self != Role::Alarm && document["sound"]["silent"] == true {
            return 0.0;
        }
        let (key, start) = self.volume_key();
        let least = if self == Role::Alarm {
            ALARM_LEAST
        } else {
            0.0
        };
        document["sound"][key]
            .as_f64()
            .filter(|volume| volume.is_finite())
            .unwrap_or(start)
            .clamp(least, 1.0)
    }
}

/// Denial's settings as the running session has them, else the person's file,
/// which holds only what they changed.
fn files() -> impl Iterator<Item = PathBuf> {
    let folder = |name: &str| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let config =
        folder("XDG_CONFIG_HOME").or_else(|| folder("HOME").map(|home| home.join(".config")));
    [folder("XDG_RUNTIME_DIR"), config]
        .into_iter()
        .flatten()
        .map(|folder| folder.join("denial/settings.json"))
}

/// Follows a sound's volume in Denial's settings.
pub struct Volume {
    role: Role,
    seen: Option<(PathBuf, SystemTime)>,
    now: f64,
}

impl Volume {
    pub fn of(role: Role) -> Self {
        let mut volume = Self {
            role,
            seen: None,
            now: role.volume(&Value::Null),
        };
        volume.read();
        volume
    }

    /// The volume now. The file is read only when it has changed.
    pub fn read(&mut self) -> f64 {
        let found = files().find_map(|path| {
            let changed = std::fs::metadata(&path).ok()?.modified().ok()?;
            Some((path, changed))
        });
        if found != self.seen {
            if let Some((path, _)) = &found
                && let Some(document) = std::fs::read(path)
                    .ok()
                    .and_then(|text| serde_json::from_slice(&text).ok())
            {
                self.now = self.role.volume(&document);
            }
            self.seen = found;
        }
        self.now
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn each_sound_has_a_volume_of_its_own() {
        let document = json!({"sound": {
            "ringVolume": 0.9, "notificationVolume": 0.0, "alarmVolume": 0.5,
        }});
        assert_eq!(Role::Ringtone.volume(&document), 0.9);
        assert_eq!(Role::Notification.volume(&document), 0.0);
        assert_eq!(Role::Alarm.volume(&document), 0.5);
        let start = Role::ALL.map(|role| role.volume(&Value::Null));
        assert_eq!(start, [0.8, 0.6, 0.8]);
        let odd = json!({"sound": {"ringVolume": 7, "notificationVolume": "loud"}});
        assert_eq!(Role::Ringtone.volume(&odd), 1.0);
        assert_eq!(Role::Notification.volume(&odd), 0.6);
    }

    #[test]
    fn silent_mode_leaves_only_alarms() {
        let document = json!({"sound": {
            "silent": true,
            "ringVolume": 0.9, "notificationVolume": 0.6, "alarmVolume": 0.5,
        }});
        let volumes = Role::ALL.map(|role| (role, role.volume(&document)));
        for (role, volume) in volumes {
            assert_eq!(volume, if role == Role::Alarm { 0.5 } else { 0.0 });
        }
        let off = json!({"sound": {"silent": false, "ringVolume": 0.9}});
        assert_eq!(Role::Ringtone.volume(&off), 0.9);
    }

    #[test]
    fn an_alarm_is_never_silent() {
        let document = json!({"sound": {"alarmVolume": 0.0}});
        assert_eq!(Role::Alarm.volume(&document), ALARM_LEAST);
    }
}
