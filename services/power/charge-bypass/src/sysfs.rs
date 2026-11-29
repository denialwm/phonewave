//! The kernel's side: finding the battery the bypass may hold, and reading
//! and writing its files.
//!
//! Nothing here knows a device. A battery is supported when the kernel
//! offers what a hold needs, and says so by its files:
//!
//! 1. the supply is of type `Battery`;
//! 2. its `charge_behaviour` lists `inhibit-charge` and can be written;
//! 3. its `charge_hold_floor` exists and reads 1 to 100: the level below
//!    which the kernel ignores a hold. A kernel without it could leave a hold
//!    behind that drains the battery, so no floor is no bypass.
//!
//! Every function takes the directory that lists the supplies, so that a
//! test can use a made up tree.

use std::fmt;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// Where the kernel lists the power supplies.
pub const POWER_SUPPLY: &str = "/sys/class/power_supply";

const INHIBIT: &str = "inhibit-charge";
const AUTO: &str = "auto";

/// Why a battery cannot be held.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unsupported {
    /// No power supply is a battery.
    NoBattery,
    /// The battery has no `charge_behaviour`.
    NoBehaviour { battery: String },
    /// Its `charge_behaviour` does not offer `inhibit-charge`.
    NoInhibit { battery: String },
    /// Its `charge_behaviour` cannot be written.
    NotWritable { battery: String },
    /// It has no `charge_hold_floor`: the kernel does not limit holds.
    NoFloor { battery: String },
    /// Its `charge_hold_floor` is not a level from 1 to 100.
    BadFloor { battery: String, value: String },
}

impl fmt::Display for Unsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoBattery => write!(f, "no power supply is a battery"),
            Self::NoBehaviour { battery } => {
                write!(f, "{battery} has no charge_behaviour")
            }
            Self::NoInhibit { battery } => {
                write!(f, "{battery} does not offer inhibit-charge")
            }
            Self::NotWritable { battery } => {
                write!(f, "{battery}: charge_behaviour cannot be written")
            }
            Self::NoFloor { battery } => write!(
                f,
                "{battery} has no charge_hold_floor: the kernel does not limit holds"
            ),
            Self::BadFloor { battery, value } => write!(
                f,
                "{battery}: charge_hold_floor is {value:?}, not a level from 1 to 100"
            ),
        }
    }
}

impl std::error::Error for Unsupported {}

/// A battery the bypass may hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Battery {
    dir: PathBuf,
    name: String,
    floor: u8,
}

impl Battery {
    /// The supply's name, such as `qcom-battmgr-bat`.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The level below which the kernel ignores a hold.
    #[must_use]
    pub fn floor(&self) -> u8 {
        self.floor
    }

    fn open(dir: &Path, name: &str) -> Result<Self, Unsupported> {
        let battery = name.to_owned();
        let behaviour = dir.join("charge_behaviour");
        let text = fs::read_to_string(&behaviour).map_err(|_| Unsupported::NoBehaviour {
            battery: battery.clone(),
        })?;
        if !behaviours(&text).any(|offered| offered == INHIBIT) {
            return Err(Unsupported::NoInhibit { battery });
        }
        let writable = fs::metadata(&behaviour)
            .map(|meta| meta.permissions().mode() & 0o200 != 0)
            .unwrap_or(false);
        if !writable {
            return Err(Unsupported::NotWritable { battery });
        }
        let raw = fs::read_to_string(dir.join("charge_hold_floor")).map_err(|_| {
            Unsupported::NoFloor {
                battery: battery.clone(),
            }
        })?;
        let floor = match raw.trim().parse::<u8>() {
            Ok(floor) if (1..=100).contains(&floor) => floor,
            _ => {
                return Err(Unsupported::BadFloor {
                    battery,
                    value: raw.trim().to_owned(),
                });
            }
        };
        Ok(Self {
            dir: dir.to_owned(),
            name: name.to_owned(),
            floor,
        })
    }

    /// The charge level, in percent.
    ///
    /// # Errors
    ///
    /// When the kernel does not answer, or answers with no level.
    pub fn level(&self) -> io::Result<u8> {
        let text = fs::read_to_string(self.dir.join("capacity"))?;
        let level: u32 = text
            .trim()
            .parse()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "capacity is not a number"))?;
        Ok(u8::try_from(level.min(100)).unwrap_or(100))
    }

    /// Whether the kernel holds the charge now: `inhibit-charge` is the
    /// behaviour in brackets.
    ///
    /// # Errors
    ///
    /// When the kernel does not answer.
    pub fn held(&self) -> io::Result<bool> {
        let text = fs::read_to_string(self.dir.join("charge_behaviour"))?;
        let held = format!("[{INHIBIT}]");
        Ok(text.split_whitespace().any(|token| token == held))
    }

    /// Holds the charge, or gives it back to the kernel.
    ///
    /// # Errors
    ///
    /// When the kernel refuses the write.
    pub fn set_hold(&self, hold: bool) -> io::Result<()> {
        fs::write(
            self.dir.join("charge_behaviour"),
            if hold { INHIBIT } else { AUTO },
        )
    }
}

/// The behaviours a `charge_behaviour` file offers, without the brackets
/// around the one in use.
fn behaviours(text: &str) -> impl Iterator<Item = &str> {
    text.split_whitespace()
        .map(|token| token.trim_matches(['[', ']']))
}

fn read_trimmed(path: PathBuf) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|text| text.trim().to_owned())
}

/// The names and directories of the supplies under `root`, in name order.
fn supplies(root: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut supplies: Vec<(String, PathBuf)> = entries
        .filter_map(Result::ok)
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().into_owned(),
                entry.path(),
            )
        })
        .collect();
    supplies.sort();
    supplies
}

/// Finds the battery the bypass may hold, by type and by what it offers: the
/// first one that passes. When none does, the reason is the first battery's.
///
/// # Errors
///
/// When no battery can be held.
pub fn find(root: &Path) -> Result<Battery, Unsupported> {
    let mut reason = None;
    for (name, dir) in supplies(root) {
        if read_trimmed(dir.join("type")).as_deref() != Some("Battery") {
            continue;
        }
        match Battery::open(&dir, &name) {
            Ok(battery) => return Ok(battery),
            Err(error) => {
                reason.get_or_insert(error);
            }
        }
    }
    Err(reason.unwrap_or(Unsupported::NoBattery))
}

/// Whether a charger is connected: any supply that is not a battery and is
/// online, by its `online` file, whatever its name.
///
/// # Errors
///
/// When the supplies cannot be listed.
pub fn plugged(root: &Path) -> io::Result<bool> {
    for entry in fs::read_dir(root)? {
        let Ok(entry) = entry else { continue };
        let dir = entry.path();
        if read_trimmed(dir.join("type")).as_deref() == Some("Battery") {
            continue;
        }
        let online = read_trimmed(dir.join("online")).and_then(|text| text.parse::<u32>().ok());
        if online.is_some_and(|online| online > 0) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A made up `power_supply` directory, removed when it goes.
    struct Tree {
        root: PathBuf,
    }

    impl Tree {
        fn new() -> Self {
            static COUNT: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::temp_dir().join(format!(
                "charge-bypass-{}-{}",
                std::process::id(),
                COUNT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&root).unwrap();
            Self { root }
        }

        fn supply(&self, name: &str, files: &[(&str, &str)]) -> &Self {
            let dir = self.root.join(name);
            fs::create_dir_all(&dir).unwrap();
            for (file, content) in files {
                let path = dir.join(file);
                fs::write(&path, content).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            }
            self
        }

        fn mode(&self, name: &str, file: &str, mode: u32) {
            let path = self.root.join(name).join(file);
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        }

        fn read(&self, name: &str, file: &str) -> String {
            fs::read_to_string(self.root.join(name).join(file)).unwrap()
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    const BEHAVIOURS: &str = "[auto] inhibit-charge force-discharge\n";

    /// The battery of the phone: what the kernel lists.
    fn supported(tree: &Tree, name: &str) {
        tree.supply(
            name,
            &[
                ("type", "Battery\n"),
                ("capacity", "88\n"),
                ("charge_behaviour", BEHAVIOURS),
                ("charge_hold_floor", "15\n"),
            ],
        );
    }

    #[test]
    fn finds_the_battery_that_offers_the_hold_and_its_floor() {
        let tree = Tree::new();
        supported(&tree, "qcom-battmgr-bat");
        let battery = find(&tree.root).unwrap();
        assert_eq!(battery.name(), "qcom-battmgr-bat");
        assert_eq!(battery.floor(), 15);
    }

    #[test]
    fn finds_it_by_type_and_not_by_name_or_neighbours() {
        let tree = Tree::new();
        tree.supply("ac", &[("type", "Mains\n"), ("online", "1\n")]);
        tree.supply("usb", &[("type", "USB\n"), ("online", "0\n")]);
        supported(&tree, "some-other-name0");
        assert_eq!(find(&tree.root).unwrap().name(), "some-other-name0");
    }

    #[test]
    fn no_battery_no_bypass() {
        let tree = Tree::new();
        tree.supply("usb", &[("type", "USB\n"), ("online", "1\n")]);
        assert_eq!(find(&tree.root), Err(Unsupported::NoBattery));
        assert_eq!(
            find(&tree.root.join("missing")),
            Err(Unsupported::NoBattery),
            "a directory that is not there lists no supply"
        );
    }

    #[test]
    fn a_battery_without_charge_behaviour_is_refused() {
        let tree = Tree::new();
        tree.supply(
            "bat",
            &[("type", "Battery\n"), ("charge_hold_floor", "15\n")],
        );
        assert_eq!(
            find(&tree.root),
            Err(Unsupported::NoBehaviour {
                battery: "bat".into()
            })
        );
    }

    #[test]
    fn a_battery_that_cannot_inhibit_the_charge_is_refused() {
        let tree = Tree::new();
        tree.supply(
            "bat",
            &[
                ("type", "Battery\n"),
                ("charge_behaviour", "[auto] force-discharge\n"),
                ("charge_hold_floor", "15\n"),
            ],
        );
        assert_eq!(
            find(&tree.root),
            Err(Unsupported::NoInhibit {
                battery: "bat".into()
            })
        );
    }

    #[test]
    fn a_charge_behaviour_that_cannot_be_written_is_refused() {
        let tree = Tree::new();
        supported(&tree, "bat");
        tree.mode("bat", "charge_behaviour", 0o444);
        assert_eq!(
            find(&tree.root),
            Err(Unsupported::NotWritable {
                battery: "bat".into()
            })
        );
    }

    #[test]
    fn a_battery_without_a_hold_floor_is_refused() {
        // The battery of a kernel that does not limit holds, such as the
        // other variants of the driver.
        let tree = Tree::new();
        tree.supply(
            "bat",
            &[("type", "Battery\n"), ("charge_behaviour", BEHAVIOURS)],
        );
        assert_eq!(
            find(&tree.root),
            Err(Unsupported::NoFloor {
                battery: "bat".into()
            })
        );
    }

    #[test]
    fn a_hold_floor_that_is_not_a_level_from_1_to_100_is_refused() {
        for value in ["0\n", "101\n", "-1\n", "abc\n", "\n", "15 16\n"] {
            let tree = Tree::new();
            tree.supply(
                "bat",
                &[
                    ("type", "Battery\n"),
                    ("charge_behaviour", BEHAVIOURS),
                    ("charge_hold_floor", value),
                ],
            );
            assert_eq!(
                find(&tree.root),
                Err(Unsupported::BadFloor {
                    battery: "bat".into(),
                    value: value.trim().into()
                }),
                "{value:?}"
            );
        }
    }

    #[test]
    fn the_floor_is_read_as_the_kernel_has_it() {
        for (value, floor) in [("1\n", 1), ("20\n", 20), ("100\n", 100)] {
            let tree = Tree::new();
            tree.supply(
                "bat",
                &[
                    ("type", "Battery\n"),
                    ("charge_behaviour", BEHAVIOURS),
                    ("charge_hold_floor", value),
                ],
            );
            assert_eq!(find(&tree.root).unwrap().floor(), floor);
        }
    }

    #[test]
    fn takes_the_first_battery_that_passes() {
        let tree = Tree::new();
        // A gauge battery with nothing to hold, then the phone's.
        tree.supply("a-gauge", &[("type", "Battery\n"), ("capacity", "88\n")]);
        supported(&tree, "b-phone");
        assert_eq!(find(&tree.root).unwrap().name(), "b-phone");
    }

    #[test]
    fn when_no_battery_passes_the_reason_is_the_first_ones() {
        let tree = Tree::new();
        tree.supply("a-gauge", &[("type", "Battery\n")]);
        tree.supply(
            "b-bat",
            &[("type", "Battery\n"), ("charge_behaviour", BEHAVIOURS)],
        );
        assert_eq!(
            find(&tree.root),
            Err(Unsupported::NoBehaviour {
                battery: "a-gauge".into()
            })
        );
    }

    #[test]
    fn reads_the_charge_level() {
        let tree = Tree::new();
        supported(&tree, "bat");
        let battery = find(&tree.root).unwrap();
        assert_eq!(battery.level().unwrap(), 88);

        tree.supply("bat", &[("capacity", "100\n")]);
        assert_eq!(battery.level().unwrap(), 100);
        tree.supply("bat", &[("capacity", "250\n")]);
        assert_eq!(battery.level().unwrap(), 100, "a level is at most 100");
        tree.supply("bat", &[("capacity", "unknown\n")]);
        assert_eq!(
            battery.level().unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn sees_a_hold_by_the_behaviour_in_brackets() {
        let tree = Tree::new();
        supported(&tree, "bat");
        let battery = find(&tree.root).unwrap();
        assert!(!battery.held().unwrap());
        tree.supply(
            "bat",
            &[(
                "charge_behaviour",
                "auto [inhibit-charge] force-discharge\n",
            )],
        );
        assert!(battery.held().unwrap());
        tree.supply(
            "bat",
            &[(
                "charge_behaviour",
                "auto inhibit-charge [force-discharge]\n",
            )],
        );
        assert!(!battery.held().unwrap());
    }

    #[test]
    fn holds_and_gives_the_charge_back_by_writing_the_behaviour() {
        let tree = Tree::new();
        supported(&tree, "bat");
        let battery = find(&tree.root).unwrap();
        battery.set_hold(true).unwrap();
        assert_eq!(tree.read("bat", "charge_behaviour"), "inhibit-charge");
        battery.set_hold(false).unwrap();
        assert_eq!(tree.read("bat", "charge_behaviour"), "auto");
    }

    #[test]
    fn a_charger_is_connected_when_a_supply_that_is_not_a_battery_is_online() {
        let tree = Tree::new();
        supported(&tree, "bat");
        tree.supply("usb", &[("type", "USB\n"), ("online", "0\n")]);
        tree.supply("wls", &[("type", "Wireless\n"), ("online", "0\n")]);
        assert!(!plugged(&tree.root).unwrap());

        tree.supply("usb", &[("online", "1\n")]);
        assert!(plugged(&tree.root).unwrap());
        tree.supply("usb", &[("online", "0\n")]);
        tree.supply("wls", &[("online", "1\n")]);
        assert!(plugged(&tree.root).unwrap(), "a wireless charger counts");
    }

    #[test]
    fn a_battery_or_a_supply_without_online_is_not_a_charger() {
        let tree = Tree::new();
        // A battery that happens to carry an online file.
        tree.supply("bat", &[("type", "Battery\n"), ("online", "1\n")]);
        tree.supply("odd", &[("type", "USB\n")]);
        assert!(!plugged(&tree.root).unwrap());
    }

    #[test]
    fn a_supply_list_that_cannot_be_read_is_an_error() {
        let tree = Tree::new();
        assert!(plugged(&tree.root.join("missing")).is_err());
    }

    #[test]
    fn says_why_in_words() {
        let reasons = [
            Unsupported::NoBattery,
            Unsupported::NoBehaviour {
                battery: "bat".into(),
            },
            Unsupported::NoInhibit {
                battery: "bat".into(),
            },
            Unsupported::NotWritable {
                battery: "bat".into(),
            },
            Unsupported::NoFloor {
                battery: "bat".into(),
            },
            Unsupported::BadFloor {
                battery: "bat".into(),
                value: "0".into(),
            },
        ];
        for reason in reasons {
            let text = reason.to_string();
            assert!(!text.is_empty());
            if reason != Unsupported::NoBattery {
                assert!(text.contains("bat"), "{text}");
            }
        }
    }
}
