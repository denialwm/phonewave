//! The phone this runs on, as the early userspace sees it: the codename
//! from the board's compatible, the slot the bootloader started, the
//! running kernel and the partitions by name.

use std::fs;
use std::path::{Path, PathBuf};

pub struct Phone {
    /// roadstr, from the first compatible string, motorola,roadstr.
    pub codename: String,
    /// The device tree's model.
    pub model: String,
    /// "_a" or "_b"; empty on a phone without slots.
    pub slot: String,
    /// `uname -r`.
    pub kernel: String,
    /// The day the running kernel was built, YYYY-MM-DD; empty when its
    /// version string names none.
    pub built: String,
}

impl Phone {
    pub fn read() -> Result<Phone, String> {
        let compatible = fs::read("/proc/device-tree/compatible")
            .map_err(|error| format!("the device tree: {error}"))?;
        let codename = codename(&compatible).ok_or("the device tree names no board")?;
        let model = fs::read("/proc/device-tree/model")
            .map(|bytes| text(&bytes))
            .unwrap_or_default();
        let kernel = read_trimmed("/proc/sys/kernel/osrelease");
        let built = built(&read_trimmed("/proc/sys/kernel/version"));
        let slot = slot(
            &fs::read_to_string("/proc/bootconfig").unwrap_or_default(),
            &fs::read_to_string("/proc/cmdline").unwrap_or_default(),
        );
        Ok(Phone {
            codename,
            model,
            slot,
            kernel,
            built,
        })
    }

    /// The partition `part` of the running slot.
    pub fn partition(&self, part: &str) -> Result<Partition, String> {
        let name = format!("{part}{}", self.slot);
        Partition::find(Path::new("/sys/class/block"), &name)
            .ok_or_else(|| format!("no partition {name}"))
    }
}

pub struct Partition {
    pub name: String,
    pub dev: PathBuf,
    pub size: u64,
}

impl Partition {
    /// The block device whose uevent says PARTNAME=`name`: UFS LUNs and
    /// their sdX names change between boots.
    fn find(class: &Path, name: &str) -> Option<Partition> {
        let wanted = format!("PARTNAME={name}");
        for entry in fs::read_dir(class).ok()?.flatten() {
            let dir = entry.path();
            let uevent = fs::read_to_string(dir.join("uevent")).unwrap_or_default();
            if !uevent.lines().any(|line| line == wanted) {
                continue;
            }
            let sectors: u64 = read_trimmed(dir.join("size")).parse().ok()?;
            return Some(Partition {
                name: name.to_owned(),
                dev: Path::new("/dev").join(entry.file_name()),
                size: sectors * 512,
            });
        }
        None
    }
}

fn read_trimmed(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path)
        .map(|text| text.trim().to_owned())
        .unwrap_or_default()
}

/// A device tree string without its NULs.
fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .trim_end_matches('\0')
        .replace('\0', " ")
        .trim()
        .to_owned()
}

/// What follows the comma of the first compatible string, as the early
/// userspace takes it.
fn codename(compatible: &[u8]) -> Option<String> {
    let first = compatible.split(|&b| b == 0).next()?;
    let first = std::str::from_utf8(first).ok()?;
    let name = first.split_once(',').map_or(first, |(_, name)| name);
    (!name.is_empty()).then(|| name.to_owned())
}

/// androidboot.slot_suffix, from bootconfig or the command line.
fn slot(bootconfig: &str, cmdline: &str) -> String {
    let from_bootconfig = bootconfig.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key.trim() == "androidboot.slot_suffix").then(|| value.trim().trim_matches('"').to_owned())
    });
    let suffix = from_bootconfig.or_else(|| {
        cmdline
            .split_whitespace()
            .find_map(|word| word.strip_prefix("androidboot.slot_suffix="))
            .map(str::to_owned)
    });
    match suffix.as_deref() {
        Some(suffix @ ("_a" | "_b")) => suffix.to_owned(),
        _ => String::new(),
    }
}

/// The build day in the kernel's version string: perpetua's
/// "#1 SMP PREEMPT 2026-12-20 12:54:29 UTC", or the kernel's own
/// "#1 SMP PREEMPT Sat Dec 20 12:54:29 UTC 2026".
fn built(version: &str) -> String {
    let words: Vec<&str> = version.split_whitespace().collect();
    let iso = words.iter().find(|word| {
        word.len() == 10
            && word.bytes().enumerate().all(|(i, b)| match i {
                4 | 7 => b == b'-',
                _ => b.is_ascii_digit(),
            })
    });
    if let Some(day) = iso {
        return (*day).to_owned();
    }
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month = words
        .iter()
        .position(|word| MONTHS.contains(word))
        .and_then(|at| {
            let month = MONTHS.iter().position(|m| m == &words[at])? + 1;
            let day: u32 = words.get(at + 1)?.parse().ok()?;
            Some((month, day))
        });
    let year = words
        .last()
        .and_then(|word| word.parse::<u32>().ok())
        .filter(|year| *year > 2000);
    match (month, year) {
        (Some((month, day)), Some(year)) => format!("{year:04}-{month:02}-{day:02}"),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_codename_follows_the_comma() {
        assert_eq!(
            codename(b"nubia,nx809j\0qcom,kaanapali\0").as_deref(),
            Some("nx809j")
        );
        assert_eq!(codename(b"\0").as_deref(), None);
    }

    #[test]
    fn the_slot_comes_from_bootconfig_first() {
        assert_eq!(
            slot(
                "androidboot.slot_suffix = \"_a\"\n",
                "androidboot.slot_suffix=_b"
            ),
            "_a"
        );
        assert_eq!(slot("", "quiet androidboot.slot_suffix=_b rw"), "_b");
        assert_eq!(slot("", "quiet"), "");
        assert_eq!(slot("androidboot.slot_suffix = \"_c\"\n", ""), "");
    }

    #[test]
    fn the_build_day_reads_in_both_forms() {
        assert_eq!(
            built("#1 SMP PREEMPT 2026-12-20 12:54:29 UTC"),
            "2026-12-20"
        );
        assert_eq!(
            built("#1 SMP PREEMPT_DYNAMIC Sat Dec  6 12:54:29 UTC 2026"),
            "2026-12-06"
        );
        assert_eq!(built("#1 SMP"), "");
    }

    #[test]
    fn partitions_are_found_by_name() {
        let class = tempfile::tempdir().unwrap();
        for (dev, name, sectors) in [("sda12", "boot_a", 196608), ("sda13", "boot_b", 196608)] {
            let dir = class.path().join(dev);
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("uevent"), format!("MAJOR=8\nPARTNAME={name}\n")).unwrap();
            fs::write(dir.join("size"), format!("{sectors}\n")).unwrap();
        }
        let found = Partition::find(class.path(), "boot_b").unwrap();
        assert_eq!(found.dev, Path::new("/dev/sda13"));
        assert_eq!(found.size, 100663296);
        assert!(Partition::find(class.path(), "init_boot_b").is_none());
    }
}
