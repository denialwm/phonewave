//! The list of boot images packages.denialwm.org offers, as image/publish
//! writes and signs it: for each phone its kernels, and the init_boot every
//! phone with an init_boot partition shares, newest first.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// The only format this reads.
pub const FORMAT: u32 = 1;

/// The partitions a boot update writes.
pub const BOOT: &str = "boot";
pub const INIT_BOOT: &str = "init_boot";

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Index {
    pub format: u32,
    /// When image/publish signed it, RFC 3339 in UTC: a phone never takes a
    /// list older than the one it holds.
    pub signed: String,
    #[serde(default)]
    pub init_boot: Vec<Release>,
    pub devices: BTreeMap<String, Device>,
}

/// What a phone's device.toml says in `[boot]`, and its kernels.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Device {
    pub model: String,
    /// "boot", and "init_boot" where the phone has one; without it the
    /// boot image carries the early userspace after its kernel.
    pub partitions: Vec<String>,
    /// Phonewave writes them from the running system.
    pub running: bool,
    /// The bootloader's fastboot writes them: the way back when a kernel
    /// does not start.
    pub bootloader: bool,
    #[serde(default)]
    pub boot: Vec<Release>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct Release {
    /// devices-578 for a kernel, the date and commit for an init_boot.
    pub id: String,
    /// The day it was built, YYYY-MM-DD.
    pub date: String,
    /// The kernel release (`uname -r`), or the Phonewave commit of an
    /// init_boot.
    pub version: String,
    /// One line about what changed; may be empty.
    #[serde(default)]
    pub note: String,
    /// The zstd-compressed image, relative to the list's own address.
    pub file: String,
    /// The image as it is written, the whole partition.
    pub size: u64,
    pub sha256: String,
    pub packed_size: u64,
    pub packed_sha256: String,
}

impl Index {
    /// Reads and checks a list: what is wrong in it is never half used.
    pub fn parse(text: &[u8]) -> Result<Index, String> {
        let index: Index =
            serde_json::from_slice(text).map_err(|error| format!("the list: {error}"))?;
        if index.format != FORMAT {
            return Err(format!(
                "the list is in format {}; this phonewave-boot reads {FORMAT}: update it",
                index.format
            ));
        }
        if index.signed.len() < 20 {
            return Err("the list says no time it was signed".into());
        }
        for release in &index.init_boot {
            release.check()?;
        }
        for (codename, device) in &index.devices {
            if device.partitions.is_empty()
                || device
                    .partitions
                    .iter()
                    .any(|part| part != BOOT && part != INIT_BOOT)
            {
                return Err(format!("the list's {codename}: unknown partitions"));
            }
            for release in &device.boot {
                release.check()?;
            }
        }
        Ok(index)
    }

    /// What `part` offers `codename`, newest first; None when the phone or
    /// the partition is not in the list.
    pub fn releases(&self, codename: &str, part: &str) -> Option<&[Release]> {
        let device = self.devices.get(codename)?;
        if !device.partitions.iter().any(|name| name == part) {
            return None;
        }
        match part {
            BOOT => Some(&device.boot),
            INIT_BOOT => Some(&self.init_boot),
            _ => None,
        }
    }
}

impl Release {
    fn check(&self) -> Result<(), String> {
        let hex = |text: &str| text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit());
        let fine = !self.id.is_empty()
            && self.id.bytes().all(|b| b.is_ascii_graphic() && b != b'/')
            && self.date.len() == 10
            && hex(&self.sha256)
            && hex(&self.packed_sha256)
            && self.size > 0
            && self.packed_size > 0
            && !self.file.is_empty()
            && !self.file.starts_with('/')
            && !self.file.contains("..")
            && !self.file.contains("://");
        if fine {
            Ok(())
        } else {
            Err(format!("the list's release {:?} is malformed", self.id))
        }
    }
}

/// The release newer than what is installed: `installed` when the phone
/// holds a published one, else the day what it holds was built, compared
/// with the newest release's. An empty `built` is an image that says no
/// day, as every init_boot from before the list: the newest is newer.
pub fn newer<'a>(
    releases: &'a [Release],
    installed: Option<&Release>,
    built: &str,
) -> Option<&'a Release> {
    let newest = releases.first()?;
    match installed {
        Some(installed) if installed.id == newest.id => None,
        Some(installed) => releases
            .iter()
            .position(|release| release.id == installed.id)
            .filter(|&at| at > 0)
            .map(|_| newest)
            .or_else(|| (newest.date.as_str() > installed.date.as_str()).then_some(newest)),
        None => (built.is_empty() || newest.date.as_str() > built).then_some(newest),
    }
}

/// Where a release's file is: beside the list.
pub fn file_url(index_url: &str, file: &str) -> String {
    match index_url.rfind('/') {
        Some(at) => format!("{}/{file}", &index_url[..at]),
        None => file.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(id: &str, date: &str) -> Release {
        Release {
            id: id.into(),
            date: date.into(),
            version: "7.3.7".into(),
            note: String::new(),
            file: format!("nx809j/{id}.img.zst"),
            size: 100,
            sha256: "a".repeat(64),
            packed_size: 50,
            packed_sha256: "b".repeat(64),
        }
    }

    fn index() -> String {
        serde_json::json!({
            "format": 1,
            "signed": "2026-12-20T18:00:00Z",
            "init_boot": [release("2026.12.20-1e1d255", "2026-12-20")],
            "devices": {
                "nx809j": {
                    "model": "Nubia RedMagic 11 Pro",
                    "partitions": ["boot", "init_boot"],
                    "running": true,
                    "bootloader": false,
                    "boot": [release("devices-578", "2026-12-20"), release("devices-509", "2026-12-08")]
                },
                "pissarro": {
                    "model": "Xiaomi Redmi Note 11 Pro+ 5G",
                    "partitions": ["boot"],
                    "running": false,
                    "bootloader": true,
                    "boot": [release("devices-28", "2026-11-30")]
                }
            }
        })
        .to_string()
    }

    #[test]
    fn a_list_reads_back() {
        let index = Index::parse(index().as_bytes()).unwrap();
        assert_eq!(index.releases("nx809j", BOOT).unwrap().len(), 2);
        assert_eq!(index.releases("nx809j", INIT_BOOT).unwrap().len(), 1);
        // A phone without an init_boot partition is offered none.
        assert!(index.releases("pissarro", INIT_BOOT).is_none());
        assert!(index.releases("roadstr", BOOT).is_none());
    }

    #[test]
    fn a_file_outside_the_list_is_refused() {
        let text = index().replace("nx809j/devices-509.img.zst", "../../etc/passwd");
        assert!(Index::parse(text.as_bytes()).is_err());
        let text = index().replace("nx809j/devices-509.img.zst", "https://elsewhere/x");
        assert!(Index::parse(text.as_bytes()).is_err());
    }

    #[test]
    fn another_format_is_refused() {
        let text = index().replace("\"format\":1", "\"format\":2");
        assert!(
            Index::parse(text.as_bytes())
                .unwrap_err()
                .contains("format 2")
        );
    }

    #[test]
    fn the_newest_is_offered_over_an_older_one() {
        let releases = [
            release("devices-578", "2026-12-20"),
            release("devices-509", "2026-12-08"),
        ];
        assert_eq!(
            newer(&releases, Some(&releases[1]), "").map(|r| r.id.as_str()),
            Some("devices-578")
        );
        assert_eq!(newer(&releases, Some(&releases[0]), ""), None);
    }

    #[test]
    fn an_unpublished_build_compares_by_day() {
        let releases = [release("devices-578", "2026-12-20")];
        assert!(newer(&releases, None, "2026-12-18").is_some());
        assert!(newer(&releases, None, "2026-12-20").is_none());
        // An init_boot from before the list says no day.
        assert!(newer(&releases, None, "").is_some());
    }

    #[test]
    fn files_sit_beside_the_list() {
        assert_eq!(
            file_url(
                "https://packages.denialwm.org/images/boot/index.json.asc",
                "nx809j/devices-578.img.zst"
            ),
            "https://packages.denialwm.org/images/boot/nx809j/devices-578.img.zst"
        );
    }
}
