//! The phone's own folders that keep the person's data, such as the journal,
//! the Wi-Fi networks and the Bluetooth pairings, under the key with the
//! person's home.
//!
//! The packages that keep data there name the folders in
//! `/usr/lib/phonewave-encryption/folders.d/*.conf`, a folder a line, then
//! the units that keep their data in it:
//!
//! ```text
//! /var/lib/bluetooth bluetooth.service
//! ```
//!
//! The phone's setup moves them with the home, and every unlock after moves
//! one still plain, such as a later package's. A unit that only uses its
//! folder carries `ConditionPathExists=!/run/phonewave-encryption/locked`,
//! so it does not start before the PIN; at the unlock it starts where it is
//! enabled, or reloads where it already runs, as dmail does, which takes
//! the modem while the phone is locked.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::fscrypt;
use crate::migrate;
use crate::store::State;

/// Where packages name their folders.
pub const FOLDERS: &str = "/usr/lib/phonewave-encryption/folders.d";

/// The journal moves while journald writes to `/run` only.
const JOURNAL: &str = "/var/log/journal";

/// A folder and the units that keep their data in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    pub path: PathBuf,
    pub units: Vec<String>,
}

/// The folders of one file: a folder a line, an absolute path, then its
/// units; `#` starts a comment.
pub fn parse(text: &str) -> Vec<Folder> {
    text.lines()
        .filter_map(|line| {
            let mut words = line
                .split('#')
                .next()
                .unwrap_or_default()
                .split_whitespace();
            let path = words.next()?;
            if !path.starts_with('/') {
                eprintln!("phonewave-encryption: {path}: not an absolute folder, ignored");
                return None;
            }
            Some(Folder {
                path: PathBuf::from(path),
                units: words.map(str::to_owned).collect(),
            })
        })
        .collect()
}

/// Every folder the packages name, the files in name order.
pub fn load(directory: &Path) -> io::Result<Vec<Folder>> {
    let mut files: Vec<PathBuf> = match fs::read_dir(directory) {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "conf")
            })
            .collect(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    files.sort();
    let mut folders = Vec::new();
    for file in files {
        folders.extend(parse(&fs::read_to_string(file)?));
    }
    Ok(folders)
}

fn journalctl(argument: &str) {
    match Command::new("journalctl").arg(argument).status() {
        Ok(status) if status.success() => {}
        _ => eprintln!("phonewave-encryption: journalctl {argument} failed"),
    }
}

/// journald writes to `/var/log/journal` again, which it could not while
/// the folder was locked: until then it kept this boot's lines in `/run`.
pub fn flush_journal() {
    journalctl("--flush");
}

/// Moves each named folder that exists and is still plain under the key, one
/// at a time, so a folder that cannot move now, such as one a shell has open,
/// leaves the others to go; it moves at a later unlock. The key must be
/// held. Returns the folders that did not move.
pub fn protect(folders: &[Folder], state: &State) -> io::Result<Vec<PathBuf>> {
    let identifier = state.identifier()?;
    let mut left = Vec::new();
    for folder in folders {
        let path = &folder.path;
        if fs::symlink_metadata(path).is_err() {
            continue;
        }
        if fscrypt::policy(path)? == Some(identifier) && !plain_copy(path) {
            continue;
        }
        let journal = path == Path::new(JOURNAL);
        if journal {
            journalctl("--relinquish-var");
        }
        let moved = migrate::migrate(std::slice::from_ref(path), state, |_, _| {})
            .and_then(|()| migrate::finish(path, state));
        if journal {
            journalctl("--flush");
        }
        match moved {
            Ok(()) => println!("{}: under the key", path.display()),
            Err(error) => {
                eprintln!("phonewave-encryption: {}: {error}", path.display());
                left.push(path.clone());
            }
        }
    }
    Ok(left)
}

/// A move that stopped before `finish` left the plain original beside it.
fn plain_copy(path: &Path) -> bool {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".plain");
    fs::symlink_metadata(path.with_file_name(name)).is_ok()
}

fn systemctl(arguments: &[&str]) -> Option<String> {
    let output = Command::new("systemctl").args(arguments).output().ok()?;
    Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|_| output.status.success())
}

/// A unit that waited for the key: reloaded where it runs and can reload,
/// else started where it is enabled. Neither waits: the waiting units are
/// ordered after the service that runs this.
pub fn wake(unit: &str) {
    if systemctl(&["is-active", "--quiet", "--", unit]).is_some() {
        if systemctl(&["show", "--property=CanReload", "--value", "--", unit]).as_deref()
            == Some("yes")
            && systemctl(&["reload", "--no-block", "--", unit]).is_none()
        {
            eprintln!("phonewave-encryption: could not reload {unit}");
        }
        return;
    }
    let enabled = Command::new("systemctl")
        .args(["is-enabled", "--", unit])
        .output()
        .ok()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned());
    if matches!(enabled.as_deref(), Some("enabled" | "enabled-runtime"))
        && systemctl(&["start", "--no-block", "--", unit]).is_none()
    {
        eprintln!("phonewave-encryption: could not start {unit}");
    }
}

/// The units the folders name, each once, in order.
pub fn units(folders: &[Folder]) -> Vec<&str> {
    let mut units: Vec<&str> = Vec::new();
    for unit in folders.iter().flat_map(|folder| &folder.units) {
        if !units.contains(&unit.as_str()) {
            units.push(unit);
        }
    }
    units
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_a_folder_and_its_units() {
        let folders = parse(
            "# The Wi-Fi networks.\n\
             /etc/NetworkManager/system-connections NetworkManager.service\n\
             \n\
             /var/log/journal   # what every program logs\n\
             relative/folder unit.service\n\
             /var/lib/dmail/store dmail.service other.service\n",
        );
        assert_eq!(
            folders,
            vec![
                Folder {
                    path: "/etc/NetworkManager/system-connections".into(),
                    units: vec!["NetworkManager.service".into()],
                },
                Folder {
                    path: "/var/log/journal".into(),
                    units: Vec::new(),
                },
                Folder {
                    path: "/var/lib/dmail/store".into(),
                    units: vec!["dmail.service".into(), "other.service".into()],
                },
            ]
        );
    }

    #[test]
    fn units_come_once_in_order() {
        let folders =
            parse("/a NetworkManager.service\n/b NetworkManager.service bluetooth.service\n/c\n");
        assert_eq!(
            units(&folders),
            vec!["NetworkManager.service", "bluetooth.service"]
        );
    }

    #[test]
    fn files_load_in_name_order_and_only_conf() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("50-system.conf"), "/b\n").unwrap();
        fs::write(dir.path().join("10-dmail.conf"), "/a dmail.service\n").unwrap();
        fs::write(dir.path().join("README"), "/c\n").unwrap();
        let folders = load(dir.path()).unwrap();
        let paths: Vec<&Path> = folders.iter().map(|folder| folder.path.as_path()).collect();
        assert_eq!(paths, vec![Path::new("/a"), Path::new("/b")]);
        assert!(load(&dir.path().join("missing")).unwrap().is_empty());
    }
}
