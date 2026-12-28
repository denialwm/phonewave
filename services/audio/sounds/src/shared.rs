//! What the programs that play through [`crate::player`] tell each other, and
//! Denial: whose sound has the output now, how loud the output was before it
//! was raised and which streams were muted for it.
//!
//! It is in `$XDG_RUNTIME_DIR/denial-sounds`:
//!
//! - `gate`: locked (`flock`) by whoever begins or ends.
//! - `holders`: locked, shared, by every player that has the output. The
//!   last one puts everything back. The kernel lets go of the lock of a
//!   program that died, so what is here while nobody holds is only a leftover.
//! - `output-NAME`: while a sound on the output NAME is louder than that lets
//!   anything be, how the output was before, as `0 32768 32768`: 1 if it was
//!   muted, then PulseAudio's volume, 65536 for 100%, one a channel. Whoever
//!   changes the media volume meanwhile changes it here, as deniald does, and
//!   not on the output, where it would make the sound far too loud. It is what
//!   is put back.
//! - `muted`: a line for each stream that was muted,
//!   `{"index":7,"properties":{"application.name":"Music"}}`.

use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// How long another program may take to begin or end. A sound does not wait
/// longer for one that hangs.
const PATIENCE: Duration = Duration::from_secs(2);
const RAISED: &str = "output-";

pub(crate) struct Shared {
    folder: PathBuf,
}

/// An output's volume and mute before it was raised.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Before {
    pub(crate) volume: Vec<u32>,
    pub(crate) muted: bool,
}

/// A stream that was muted, and what it is known by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Muted {
    pub(crate) index: u32,
    pub(crate) properties: BTreeMap<String, String>,
}

impl Shared {
    pub(crate) fn open() -> io::Result<Self> {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|folder| folder.is_absolute())
            .ok_or_else(|| io::Error::other("no XDG_RUNTIME_DIR"))?;
        Self::at(&runtime.join("denial-sounds"))
    }

    pub(crate) fn at(folder: &Path) -> io::Result<Self> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(folder)?;
        Ok(Self {
            folder: folder.to_owned(),
        })
    }

    /// Lets one program at a time begin or end, until the file is dropped.
    /// None when another one hangs.
    pub(crate) fn gate(&self) -> Option<File> {
        let gate = self.lock_file("gate").ok()?;
        let until = Instant::now() + PATIENCE;
        while !flock(&gate, libc::LOCK_EX) {
            if Instant::now() >= until {
                return None;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Some(gate)
    }

    /// Has the output, until the file is dropped. Take the gate first.
    pub(crate) fn hold(&self) -> io::Result<File> {
        let holders = self.lock_file("holders")?;
        if flock_soon(&holders, libc::LOCK_SH) {
            Ok(holders)
        } else {
            Err(io::Error::last_os_error())
        }
    }

    /// Whether some player has the output.
    pub(crate) fn held(&self) -> bool {
        self.lock_file("holders")
            .is_ok_and(|holders| !flock_soon(&holders, libc::LOCK_EX))
    }

    fn lock_file(&self, name: &str) -> io::Result<File> {
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.folder.join(name))
    }

    fn raised_path(&self, sink: &CStr) -> Option<PathBuf> {
        let name = sink.to_str().ok().filter(|name| !name.contains('/'))?;
        Some(self.folder.join(format!("{RAISED}{name}")))
    }

    /// Notes how the output `sink` is before it is raised. What is noted
    /// already stays: it is raised then.
    pub(crate) fn raise(&self, sink: &CStr, before: &Before) -> io::Result<()> {
        let path = self
            .raised_path(sink)
            .ok_or(io::ErrorKind::InvalidFilename)?;
        if path.exists() {
            return Ok(());
        }
        let mut text = u8::from(before.muted).to_string();
        for value in &before.volume {
            text += &format!(" {value}");
        }
        // Whole at once for whoever reads it.
        let part = self.folder.join(".part");
        std::fs::write(&part, text)?;
        std::fs::rename(part, path)
    }

    /// How the output `sink` was before it was raised. None when it is not.
    pub(crate) fn before(&self, sink: &CStr) -> Option<Before> {
        let text = std::fs::read_to_string(self.raised_path(sink)?).ok()?;
        let mut values = text.split_whitespace().map(|value| value.parse().ok());
        let muted = values.next()?? != 0;
        let volume = values.collect::<Option<Vec<u32>>>()?;
        (!volume.is_empty()).then_some(Before { volume, muted })
    }

    /// The outputs that are raised.
    pub(crate) fn raised(&self) -> Vec<CString> {
        let files = std::fs::read_dir(&self.folder);
        (files.into_iter().flatten().flatten())
            .filter_map(|file| {
                let name = file.file_name().into_string().ok()?;
                CString::new(name.strip_prefix(RAISED)?).ok()
            })
            .collect()
    }

    /// The output `sink` is as it was.
    pub(crate) fn lowered(&self, sink: &CStr) {
        if let Some(path) = self.raised_path(sink) {
            let _ = std::fs::remove_file(path);
        }
    }

    /// Notes a stream before it is muted.
    pub(crate) fn mute(&self, stream: &Muted) -> io::Result<()> {
        let mut line = json!({"index": stream.index, "properties": stream.properties}).to_string();
        line.push('\n');
        // One write: lines of two programs do not mix.
        OpenOptions::new()
            .append(true)
            .create(true)
            .open(self.folder.join("muted"))?
            .write_all(line.as_bytes())
    }

    /// The streams that were muted, each once, and forgets them.
    pub(crate) fn take_muted(&self) -> Vec<Muted> {
        let path = self.folder.join("muted");
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let _ = std::fs::remove_file(path);
        let mut streams: Vec<Muted> = Vec::new();
        for line in text.lines() {
            let Ok(read) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let Some(index) = (read["index"].as_u64()).and_then(|index| index.try_into().ok())
            else {
                continue;
            };
            if streams.iter().all(|known| known.index != index) {
                let properties = serde_json::from_value(read["properties"].clone());
                streams.push(Muted {
                    index,
                    properties: properties.unwrap_or_default(),
                });
            }
        }
        streams
    }
}

/// As [`flock`], past a program that only looks whether the file is locked, as
/// deniald does, and has it for an instant.
fn flock_soon(file: &File, how: i32) -> bool {
    (0..5).any(|again| {
        if again > 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
        flock(file, how)
    })
}

/// Locks `file` without waiting. An open file of its own each time: a
/// program's own locks count as another's.
fn flock(file: &File, how: i32) -> bool {
    // SAFETY: the descriptor is open for the time of the call.
    unsafe { libc::flock(file.as_raw_fd(), how | libc::LOCK_NB) == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared(name: &str) -> (Shared, PathBuf) {
        let folder =
            std::env::temp_dir().join(format!("denial-sounds-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        (Shared::at(&folder).unwrap(), folder)
    }

    #[test]
    fn the_last_holder_is_known() {
        let (shared, folder) = shared("holders");
        assert!(!shared.held());
        let call = shared.hold().unwrap();
        let alarm = shared.hold().unwrap();
        drop(call);
        assert!(shared.held());
        drop(alarm);
        assert!(!shared.held());
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_second_sound_does_not_take_the_raised_volume_for_the_media_volume() {
        let (shared, folder) = shared("raise");
        let sink = c"alsa_output.speaker";
        assert_eq!(shared.before(sink), None);
        let quiet = Before {
            volume: vec![0, 0],
            muted: true,
        };
        shared.raise(sink, &quiet).unwrap();
        let raised = Before {
            volume: vec![65_536, 65_536],
            muted: false,
        };
        shared.raise(sink, &raised).unwrap();
        assert_eq!(shared.before(sink), Some(quiet));
        assert_eq!(shared.raised(), [sink.to_owned()]);
        shared.lowered(sink);
        assert!(shared.raised().is_empty() && shared.before(sink).is_none());
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn streams_are_unmuted_once_whoever_muted_them() {
        let (shared, folder) = shared("muted");
        assert!(shared.take_muted().is_empty());
        let stream = |index, name: &str| Muted {
            index,
            properties: [("application.name".to_owned(), name.to_owned())].into(),
        };
        for (index, name) in [(7, "Music"), (9, "\"Odd\"\n"), (7, "Music")] {
            shared.mute(&stream(index, name)).unwrap();
        }
        let expected = [stream(7, "Music"), stream(9, "\"Odd\"\n")];
        assert_eq!(shared.take_muted(), expected);
        assert!(shared.take_muted().is_empty());
        std::fs::remove_dir_all(folder).unwrap();
    }
}
