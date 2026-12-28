//! Sysfs camera flash and torch LED controller.
//!
//! Discovers a phone's camera flash/torch LED under `/sys/class/leds` (matching
//! `70-phone-session.rules`: LEDs with a `flash_strobe` attribute or `:torch` /
//! `:flash` in their name), controls torch and strobe brightness through the
//! `brightness` attribute, and always switches the LED off on `Drop`.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const SYSFS_LEDS_ROOT: &str = "/sys/class/leds";

/// Handle to a discovered Linux LED class flash or torch device.
#[derive(Debug)]
pub struct FlashLed {
    brightness: PathBuf,
    flash_strobe: Option<PathBuf>,
    max_brightness: u32,
    active: bool,
    strobe_triggered: bool,
}

impl FlashLed {
    /// Discovers a camera flash/torch LED under `/sys/class/leds`.
    pub fn discover() -> Option<Self> {
        Self::discover_in(Path::new(SYSFS_LEDS_ROOT))
    }

    /// Discovers a camera flash/torch LED under `root`.
    pub fn discover_in(root: &Path) -> Option<Self> {
        let entries = fs::read_dir(root).ok()?;
        let mut candidates: Vec<(CandidateRank, FlashLed)> = Vec::new();

        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let brightness = path.join("brightness");
            if !brightness.exists() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            let strobe_path = path.join("flash_strobe");
            let has_strobe = strobe_path.exists();
            let is_torch = name.contains(":torch");
            let is_flash = name.contains(":flash");
            if !has_strobe && !is_torch && !is_flash {
                continue;
            }

            let writable = is_writable(&brightness);
            let max_brightness = read_max_brightness(&path.join("max_brightness"));
            let rank = CandidateRank {
                writable,
                has_strobe,
                is_torch,
                is_white: name.contains("white"),
                not_front: !name.contains("front"),
                name,
            };
            let led = FlashLed {
                brightness,
                flash_strobe: has_strobe.then_some(strobe_path),
                max_brightness,
                active: false,
                strobe_triggered: false,
            };
            candidates.push((rank, led));
        }

        candidates.sort_by(|(a, _), (b, _)| a.cmp_preference(b));
        candidates.into_iter().next().map(|(_, led)| led)
    }

    /// Returns `true` when the LED's `brightness` attribute is writable by the
    /// current process.
    pub fn available(&self) -> bool {
        is_writable(&self.brightness)
    }

    /// Safe continuous torch brightness (half of `max_brightness`, or full
    /// `max_brightness` when `max_brightness <= 2`).
    fn torch_brightness(&self) -> u32 {
        if self.max_brightness <= 2 {
            self.max_brightness.max(1)
        } else {
            (self.max_brightness / 2).max(1)
        }
    }

    /// Enables or disables continuous torch illumination.
    pub fn set_torch(&mut self, on: bool) -> io::Result<()> {
        if on {
            write_u32(&self.brightness, self.torch_brightness())?;
            self.active = true;
        } else {
            if self.strobe_triggered
                && let Some(strobe) = &self.flash_strobe
            {
                let _ = write_u32(strobe, 0);
                self.strobe_triggered = false;
            }
            write_u32(&self.brightness, 0)?;
            self.active = false;
        }
        Ok(())
    }

    /// Enables high-brightness illumination for photo capture. Uses
    /// `max_brightness` on `brightness` (granted by `70-phone-session.rules`)
    /// so illumination stays steady across capture, falling back to
    /// `flash_strobe` if `brightness` cannot be written.
    pub fn strobe_on(&mut self) -> io::Result<()> {
        match write_u32(&self.brightness, self.max_brightness) {
            Ok(()) => {
                self.active = true;
                Ok(())
            }
            Err(err) => {
                if let Some(strobe) = &self.flash_strobe
                    && is_writable(strobe)
                    && write_u32(strobe, 1).is_ok()
                {
                    self.strobe_triggered = true;
                    self.active = true;
                    return Ok(());
                }
                Err(err)
            }
        }
    }

    /// Turns off capture illumination.
    pub fn strobe_off(&mut self) -> io::Result<()> {
        let mut strobe_cleared = false;
        if self.strobe_triggered
            && let Some(strobe) = &self.flash_strobe
        {
            if write_u32(strobe, 0).is_ok() {
                strobe_cleared = true;
            }
            self.strobe_triggered = false;
        }
        let result = write_u32(&self.brightness, 0);
        self.active = false;
        if result.is_err() && strobe_cleared {
            Ok(())
        } else {
            result
        }
    }

    /// Best-effort turn off of the LED (infallible; also invoked on `Drop`).
    pub fn off(&mut self) {
        if self.strobe_triggered
            && let Some(strobe) = &self.flash_strobe
        {
            let _ = write_u32(strobe, 0);
            self.strobe_triggered = false;
        }
        let _ = write_u32(&self.brightness, 0);
        self.active = false;
    }
}

impl Drop for FlashLed {
    fn drop(&mut self) {
        if self.active || self.strobe_triggered {
            self.off();
        }
    }
}

struct CandidateRank {
    writable: bool,
    has_strobe: bool,
    is_torch: bool,
    is_white: bool,
    not_front: bool,
    name: String,
}

impl CandidateRank {
    /// Orders preferred LEDs first (smaller = better).
    fn cmp_preference(&self, other: &Self) -> std::cmp::Ordering {
        other
            .writable
            .cmp(&self.writable)
            .then_with(|| other.has_strobe.cmp(&self.has_strobe))
            .then_with(|| other.is_torch.cmp(&self.is_torch))
            .then_with(|| other.not_front.cmp(&self.not_front))
            .then_with(|| other.is_white.cmp(&self.is_white))
            .then_with(|| self.name.cmp(&other.name))
    }
}

fn is_writable(path: &Path) -> bool {
    OpenOptions::new().write(true).open(path).is_ok()
}

fn read_max_brightness(path: &Path) -> u32 {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(1)
}

fn write_u32(path: &Path, value: u32) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).truncate(true).open(path)?;
    write!(file, "{value}")
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    fn temp_leds_dir(label: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "braun-flash-test-{}-{}-{id}",
            std::process::id(),
            label
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_led(root: &Path, name: &str, max_brightness: Option<u32>, strobe: bool) -> PathBuf {
        let dir = root.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("brightness"), "0").unwrap();
        if let Some(max) = max_brightness {
            fs::write(dir.join("max_brightness"), max.to_string()).unwrap();
        }
        if strobe {
            fs::write(dir.join("flash_strobe"), "0").unwrap();
        }
        dir
    }

    fn read_brightness(dir: &Path) -> u32 {
        fs::read_to_string(dir.join("brightness"))
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    #[test]
    fn discovers_flash_and_controls_torch_strobe_and_drop() {
        let root = temp_leds_dir("basic");
        // Unrelated LED must be ignored.
        make_led(&root, "green:status", Some(255), false);
        let flash_dir = make_led(&root, "white:flash", Some(255), true);

        {
            let mut led = FlashLed::discover_in(&root).expect("should find white:flash");
            assert!(led.available());

            led.set_torch(true).unwrap();
            assert_eq!(read_brightness(&flash_dir), 127);

            led.set_torch(false).unwrap();
            assert_eq!(read_brightness(&flash_dir), 0);

            led.strobe_on().unwrap();
            assert_eq!(read_brightness(&flash_dir), 255);

            led.strobe_off().unwrap();
            assert_eq!(read_brightness(&flash_dir), 0);

            // Leave torch on and let Drop turn it off.
            led.set_torch(true).unwrap();
            assert_eq!(read_brightness(&flash_dir), 127);
        }

        assert_eq!(read_brightness(&flash_dir), 0);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn discovers_torch_without_max_brightness_and_uses_default_one() {
        let root = temp_leds_dir("torch-default");
        let torch_dir = make_led(&root, "led:torch_0", None, false);

        let mut led = FlashLed::discover_in(&root).expect("should find led:torch_0");
        assert!(led.available());
        led.set_torch(true).unwrap();
        assert_eq!(read_brightness(&torch_dir), 1);
        led.off();
        assert_eq!(read_brightness(&torch_dir), 0);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn prefers_writable_led_over_readonly_flash() {
        // Skip permission test when running as root (root bypasses 0444).
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let root = temp_leds_dir("prefer-writable");
        let readonly_flash = make_led(&root, "white:flash", Some(255), true);
        let writable_torch = make_led(&root, "white:torch", Some(100), false);
        fs::set_permissions(
            readonly_flash.join("brightness"),
            fs::Permissions::from_mode(0o444),
        )
        .unwrap();

        let mut led = FlashLed::discover_in(&root).expect("should find writable torch");
        assert!(led.available());
        led.set_torch(true).unwrap();
        assert_eq!(read_brightness(&writable_torch), 50);
        assert_eq!(read_brightness(&readonly_flash), 0);
        led.off();

        let _ = fs::set_permissions(
            readonly_flash.join("brightness"),
            fs::Permissions::from_mode(0o644),
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ignores_non_flash_leds_and_missing_root() {
        let root = temp_leds_dir("empty");
        make_led(&root, "rgb:notification", Some(255), false);
        assert!(FlashLed::discover_in(&root).is_none());
        let _ = fs::remove_dir_all(&root);
        assert!(FlashLed::discover_in(&root).is_none());
    }

    #[test]
    fn small_max_brightness_uses_full_level_and_strobe_drop_clears() {
        let root = temp_leds_dir("small-max");
        let dir = make_led(&root, "white:torch", Some(2), false);

        {
            let mut led = FlashLed::discover_in(&root).expect("should find white:torch");
            led.set_torch(true).unwrap();
            assert_eq!(read_brightness(&dir), 2);
            led.strobe_on().unwrap();
            assert_eq!(read_brightness(&dir), 2);
        }
        assert_eq!(read_brightness(&dir), 0);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn strobe_falls_back_to_flash_strobe_when_brightness_readonly() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let root = temp_leds_dir("strobe-fallback");
        let dir = make_led(&root, "white:flash", Some(255), true);
        fs::set_permissions(dir.join("brightness"), fs::Permissions::from_mode(0o444)).unwrap();

        {
            let mut led = FlashLed::discover_in(&root).expect("should find white:flash");
            assert!(!led.available());
            led.strobe_on().unwrap();
            assert_eq!(
                fs::read_to_string(dir.join("flash_strobe")).unwrap().trim(),
                "1"
            );
        }
        assert_eq!(
            fs::read_to_string(dir.join("flash_strobe")).unwrap().trim(),
            "0"
        );
        let _ = fs::set_permissions(dir.join("brightness"), fs::Permissions::from_mode(0o644));
        let _ = fs::remove_dir_all(&root);
    }
}
