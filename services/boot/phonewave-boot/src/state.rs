//! What phonewave-boot keeps in /var/lib/phonewave-boot, in files the early
//! userspace's busybox reads too:
//!
//! | File | What |
//! |---|---|
//! | `index.json` | The last list whose signature checked out |
//! | `previous/PART.img` | What PART held before the last update: the whole partition |
//! | `previous/PART.sha256` | Its hash, as sha256sum writes it |
//! | `previous/PART.release` | Its release, empty when it was none of the list's |
//! | `trial` | The update that has not proved itself yet: `key=value` lines |
//! | `restored` | The trial the early userspace ended by putting the previous image back |
//! | `staged/` | Downloads on their way |

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const DIR: &str = "/var/lib/phonewave-boot";

/// Starts on the new image before it counts as failed; the early
/// userspace's boot-restore puts the previous one back at the next.
pub const TRIES: u32 = 3;

pub struct State {
    pub dir: PathBuf,
}

/// An update on trial, or one that was ended.
#[derive(Debug, Clone, PartialEq)]
pub struct Trial {
    pub part: String,
    pub release: String,
    pub sha256: String,
    /// The boot it was written in: only a later one proves it.
    pub boot: String,
    /// Starts the early userspace counted.
    pub tries: u32,
    /// In `restored` only: nothing sound was kept to write back, so the
    /// update stayed.
    pub failed: bool,
}

impl State {
    pub fn system() -> State {
        State { dir: DIR.into() }
    }

    pub fn index(&self) -> PathBuf {
        self.dir.join("index.json")
    }

    pub fn staged(&self) -> PathBuf {
        self.dir.join("staged")
    }

    pub fn previous_image(&self, part: &str) -> PathBuf {
        self.dir.join("previous").join(format!("{part}.img"))
    }

    fn previous_file(&self, part: &str, extension: &str) -> PathBuf {
        self.dir
            .join("previous")
            .join(format!("{part}.{extension}"))
    }

    /// The hash and release of the image kept for `part`, when one is.
    pub fn previous(&self, part: &str) -> Option<(String, String)> {
        if !self.previous_image(part).is_file() {
            return None;
        }
        let line = fs::read_to_string(self.previous_file(part, "sha256")).ok()?;
        let hash = line.split_whitespace().next()?.to_owned();
        let release = fs::read_to_string(self.previous_file(part, "release"))
            .map(|text| text.trim().to_owned())
            .unwrap_or_default();
        Some((hash, release))
    }

    /// Records the image just copied to `previous_image(part).partial` as
    /// the one to go back to.
    pub fn keep_previous(&self, part: &str, sha256: &str, release: &str) -> Result<(), String> {
        let image = self.previous_image(part);
        let partial = image.with_extension("img.partial");
        write_synced(
            &self.previous_file(part, "release"),
            &format!("{release}\n"),
        )?;
        write_synced(
            &self.previous_file(part, "sha256"),
            &format!("{sha256}  {part}.img\n"),
        )?;
        fs::rename(&partial, &image).map_err(|error| format!("keeping {part}: {error}"))?;
        sync_dir(&self.dir.join("previous"));
        Ok(())
    }

    pub fn trial(&self) -> Option<Trial> {
        read_trial(&self.dir.join("trial"))
    }

    pub fn restored(&self) -> Option<Trial> {
        read_trial(&self.dir.join("restored"))
    }

    pub fn start_trial(&self, trial: &Trial) -> Result<(), String> {
        let text = format!(
            "part={}\nrelease={}\nsha256={}\nboot={}\ntries={}\n",
            trial.part, trial.release, trial.sha256, trial.boot, trial.tries
        );
        write_synced(&self.dir.join("trial"), &text)
    }

    pub fn end_trial(&self) -> Result<(), String> {
        remove_synced(&self.dir.join("trial"))
    }

    pub fn forget_restored(&self) -> Result<(), String> {
        remove_synced(&self.dir.join("restored"))
    }
}

fn read_trial(path: &Path) -> Option<Trial> {
    let text = fs::read_to_string(path).ok()?;
    let values: BTreeMap<&str, &str> = text
        .lines()
        .filter_map(|line| line.split_once('='))
        .collect();
    Some(Trial {
        part: values.get("part")?.to_string(),
        release: values.get("release").unwrap_or(&"").to_string(),
        sha256: values.get("sha256").unwrap_or(&"").to_string(),
        boot: values.get("boot").unwrap_or(&"").to_string(),
        tries: values
            .get("tries")
            .and_then(|t| t.parse().ok())
            .unwrap_or(0),
        failed: values.get("failed") == Some(&"yes"),
    })
}

/// Writes through a temporary file and renames it: a power cut leaves the
/// old file or the new one.
pub fn write_synced(path: &Path, text: &str) -> Result<(), String> {
    let dir = path.parent().ok_or("no folder")?;
    fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    let partial = path.with_extension("partial");
    let mut file =
        fs::File::create(&partial).map_err(|error| format!("{}: {error}", partial.display()))?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("{}: {error}", partial.display()))?;
    fs::rename(&partial, path).map_err(|error| format!("{}: {error}", path.display()))?;
    sync_dir(dir);
    Ok(())
}

fn remove_synced(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => {
            if let Some(dir) = path.parent() {
                sync_dir(dir);
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

fn sync_dir(dir: &Path) {
    if let Ok(dir) = fs::File::open(dir) {
        let _ = dir.sync_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trial_reads_back_as_busybox_writes_it() {
        let dir = tempfile::tempdir().unwrap();
        let state = State {
            dir: dir.path().into(),
        };
        let trial = Trial {
            part: "boot".into(),
            release: "devices-578".into(),
            sha256: "a".repeat(64),
            boot: "1234".into(),
            tries: 0,
            failed: false,
        };
        state.start_trial(&trial).unwrap();
        assert_eq!(state.trial(), Some(trial.clone()));
        // The early userspace counts with sed.
        let text = fs::read_to_string(dir.path().join("trial"))
            .unwrap()
            .replace("tries=0", "tries=2");
        fs::write(dir.path().join("trial"), text).unwrap();
        assert_eq!(state.trial().unwrap().tries, 2);
        state.end_trial().unwrap();
        assert_eq!(state.trial(), None);
        state.end_trial().unwrap();
    }

    #[test]
    fn a_kept_image_names_its_hash_and_release() {
        let dir = tempfile::tempdir().unwrap();
        let state = State {
            dir: dir.path().into(),
        };
        assert_eq!(state.previous("boot"), None);
        fs::create_dir_all(dir.path().join("previous")).unwrap();
        fs::write(dir.path().join("previous/boot.img.partial"), b"ANDROID!").unwrap();
        state
            .keep_previous("boot", &"c".repeat(64), "devices-509")
            .unwrap();
        assert_eq!(
            state.previous("boot"),
            Some(("c".repeat(64), "devices-509".into()))
        );
        // As sha256sum -c reads it.
        assert_eq!(
            fs::read_to_string(dir.path().join("previous/boot.sha256")).unwrap(),
            format!("{}  boot.img\n", "c".repeat(64))
        );
    }
}
