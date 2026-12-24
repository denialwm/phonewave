//! What calls-manager reads from Denial's settings: the calls app, the
//! language, the ringtone, the ring volume and whether calls vibrate, plus an
//! inotify watcher to follow live changes while a call is ringing.

use std::ffi::{CString, OsString};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use async_io::Async;
use serde_json::Value;

const DEFAULT_CALLS_APP: &str = "org.denialwm.Calls";

/// Default incoming-call ring volume when Denial's settings do not specify one.
pub const DEFAULT_RING_VOLUME: f64 = 0.8;

/// File replaced atomically or written in place.
const WATCH_EVENTS: u32 = libc::IN_MOVED_TO | libc::IN_CLOSE_WRITE;
/// Fixed header size of `struct inotify_event` before its name field.
const EVENT_HEADER: usize = 16;

fn runtime_settings_path() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("denial/settings.json"))
}

fn config_settings_path() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .map(|dir| dir.join("denial/settings.json"))
}

/// Denial's settings document, read afresh: as the running session
/// publishes it, every default included (`$XDG_RUNTIME_DIR/denial/settings.json`),
/// else the user's own file, which holds only what they changed. Null when
/// there is none.
pub fn settings() -> Value {
    [runtime_settings_path(), config_settings_path()]
        .into_iter()
        .flatten()
        .find_map(|path| read_json(&path))
        .unwrap_or(Value::Null)
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// The calls app the user set, by its desktop entry's id: Denial's
/// `lockScreen.callsApp`, the one app Denial shows over the lock screen
/// while its call notification stands.
pub fn calls_app(settings: &Value) -> String {
    settings["lockScreen"]["callsApp"]
        .as_str()
        .filter(|app| !app.is_empty())
        .unwrap_or(DEFAULT_CALLS_APP)
        .to_owned()
}

/// Incoming-call ring volume (0.0 = silent, 1.0 = full), from Denial's
/// `sound.ringVolume`.
pub fn ring_volume(settings: &Value) -> f64 {
    settings["sound"]["ringVolume"]
        .as_f64()
        .filter(|value| value.is_finite())
        .map(|value| value.clamp(0.0, 1.0))
        .unwrap_or(DEFAULT_RING_VOLUME)
}

/// What an incoming call rings with.
#[derive(Debug, PartialEq, Eq)]
pub enum Ringtone {
    /// One of Denial's own, by name.
    Denial(String),
    Silent,
    File(PathBuf),
}

/// The ringtone, from Denial's `sound.ringtone`: "" is the default, "none"
/// silence, `denial:NAME` one of Denial's own, and anything else a file's
/// absolute path.
pub fn ringtone(settings: &Value) -> Ringtone {
    match settings["sound"]["ringtone"].as_str() {
        Some("none") => Ringtone::Silent,
        Some(path) if path.starts_with('/') => Ringtone::File(path.into()),
        tone => Ringtone::Denial(
            tone.and_then(|tone| tone.strip_prefix(denial_sounds::PREFIX))
                .unwrap_or(denial_sounds::RINGTONE)
                .to_owned(),
        ),
    }
}

/// Whether an incoming call vibrates: Denial's `sound.vibrateForCalls`.
pub fn vibrate_for_calls(settings: &Value) -> bool {
    settings["sound"]["vibrateForCalls"]
        .as_bool()
        .unwrap_or(true)
}

/// Watches Denial's runtime and config settings folders with inotify so live
/// ring volume edits reach an active ringtone immediately.
pub struct SettingsWatch {
    inotify: Async<OwnedFd>,
    names: Vec<(i32, OsString)>,
}

impl SettingsWatch {
    pub fn new() -> io::Result<Self> {
        // SAFETY: inotify_init1 takes flags only and returns a fresh fd.
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fd is a newly created descriptor nothing else owns.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let mut names = Vec::new();
        for path in [runtime_settings_path(), config_settings_path()]
            .into_iter()
            .flatten()
        {
            if let Ok(entry) = watch(&fd, &path) {
                names.push(entry);
            }
        }
        if names.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no Denial settings folder to watch",
            ));
        }
        Ok(Self {
            inotify: Async::new(fd)?,
            names,
        })
    }

    /// Waits until `settings.json` is replaced or written in any watched folder.
    pub async fn changed(&mut self) -> io::Result<()> {
        loop {
            let mut buffer = [0u8; 4096];
            let length = self
                .inotify
                .read_with(|fd| {
                    // SAFETY: read writes at most buffer.len() bytes into buffer.
                    let n = unsafe {
                        libc::read(fd.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len())
                    };
                    usize::try_from(n).map_err(|_| io::Error::last_os_error())
                })
                .await?;
            let mut events = &buffer[..length];
            let mut changed = false;
            while events.len() >= EVENT_HEADER {
                let size = u32::from_ne_bytes(events[12..16].try_into().unwrap()) as usize;
                let name = events
                    .get(EVENT_HEADER..EVENT_HEADER + size)
                    .unwrap_or_default();
                let name = name.split(|&b| b == 0).next().unwrap_or_default();
                let wd = i32::from_ne_bytes(events[0..4].try_into().unwrap());
                changed |= self
                    .names
                    .iter()
                    .any(|(watched, wanted)| *watched == wd && name == wanted.as_bytes());
                events = events.get(EVENT_HEADER + size..).unwrap_or_default();
            }
            if changed {
                return Ok(());
            }
        }
    }
}

fn watch(fd: &OwnedFd, path: &Path) -> io::Result<(i32, OsString)> {
    let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    };
    let folder = CString::new(folder.as_os_str().as_bytes())?;
    // SAFETY: folder is NUL-terminated for the duration of the syscall.
    let wd = unsafe { libc::inotify_add_watch(fd.as_raw_fd(), folder.as_ptr(), WATCH_EVENTS) };
    if wd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((wd, name.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_the_ringtone() {
        let read = |tone: Value| ringtone(&json!({"sound": {"ringtone": tone}}));
        let denial = |name: &str| Ringtone::Denial(name.into());
        assert_eq!(ringtone(&Value::Null), denial("Denial"));
        assert_eq!(read(json!("")), denial("Denial"));
        assert_eq!(read(json!(3)), denial("Denial"));
        assert_eq!(read(json!("Tide.wav")), denial("Denial"));
        assert_eq!(read(json!("denial:Night Train")), denial("Night Train"));
        assert_eq!(read(json!("none")), Ringtone::Silent);
        assert_eq!(
            read(json!("/home/user/song.mp3")),
            Ringtone::File("/home/user/song.mp3".into())
        );
    }

    #[test]
    fn calls_vibrate_unless_told_not_to() {
        assert!(vibrate_for_calls(&Value::Null));
        assert!(vibrate_for_calls(
            &json!({"sound": {"vibrateForCalls": true}})
        ));
        assert!(!vibrate_for_calls(
            &json!({"sound": {"vibrateForCalls": false}})
        ));
    }

    #[test]
    fn reads_and_clamps_ring_volume() {
        assert_eq!(ring_volume(&Value::Null), DEFAULT_RING_VOLUME);
        assert_eq!(ring_volume(&json!({})), DEFAULT_RING_VOLUME);
        assert_eq!(ring_volume(&json!({"sound": {}})), DEFAULT_RING_VOLUME);
        assert_eq!(ring_volume(&json!({"sound": {"ringVolume": 0.0}})), 0.0);
        assert_eq!(ring_volume(&json!({"sound": {"ringVolume": 0.45}})), 0.45);
        assert_eq!(ring_volume(&json!({"sound": {"ringVolume": -0.5}})), 0.0);
        assert_eq!(ring_volume(&json!({"sound": {"ringVolume": 2.5}})), 1.0);
        assert_eq!(
            ring_volume(&json!({"sound": {"ringVolume": "loud"}})),
            DEFAULT_RING_VOLUME
        );
    }
}
