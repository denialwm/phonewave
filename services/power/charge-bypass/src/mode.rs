//! Whether the phone is used as a phone or at a desk.
//!
//! Denial runs its mobile shell on the built-in panel and its desktop shell
//! on every other display. A phone with a monitor connected (HDMI, or DisplayPort
//! over USB-C) is used at a desk: its apps are not shown one at a time, and
//! one that is out of sight still runs and draws. A phone alone shows one app
//! at a time and pauses the rest.
//!
//! What the kernel says about the connectors is enough to tell: the
//! built-in panel is `DSI`, `eDP` or `LVDS`, as Denial itself counts it, and any
//! other connector with something plugged in is a desk.

use std::fs;
use std::path::Path;

/// Where the kernel lists the display connectors.
pub const DRM: &str = "/sys/class/drm";

/// How the phone is used.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Mode {
    /// Alone: one app is shown at a time.
    #[default]
    Mobile,
    /// With a monitor: apps stay open and drawing whether or not they show.
    Desktop,
}

impl Mode {
    /// The name on the bus.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Mode::Mobile => "mobile",
            Mode::Desktop => "desktop",
        }
    }

    /// The mode for the connectors under `drm` (`/sys/class/drm`).
    ///
    /// A directory that cannot be read, or that has no connector, gives
    /// [`Mode::Desktop`]: with nothing known about the screens an app is not
    /// assumed to be paused when it is out of sight, which is the way that
    /// does not end the bypass early.
    #[must_use]
    pub fn detect(drm: &Path) -> Self {
        let Ok(entries) = fs::read_dir(drm) else {
            return Mode::Desktop;
        };
        let mut seen = false;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            // `card0-DSI-1`: a connector is the card, then its own name.
            let Some((_, connector)) = name.split_once('-') else {
                continue;
            };
            if !name.starts_with("card") {
                continue;
            }
            seen = true;
            if built_in(connector) {
                continue;
            }
            let status = fs::read_to_string(entry.path().join("status")).unwrap_or_default();
            if status.trim() == "connected" {
                return Mode::Desktop;
            }
        }
        if seen { Mode::Mobile } else { Mode::Desktop }
    }
}

/// Whether the connector, such as `DSI-1`, is the phone's own panel.
fn built_in(connector: &str) -> bool {
    ["DSI-", "eDP-", "LVDS-"]
        .iter()
        .any(|kind| connector.starts_with(kind))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `drm` directory with the connectors given as (name, status).
    fn drm(connectors: &[(&str, &str)]) -> tempdir::Dir {
        let dir = tempdir::Dir::new();
        for (name, status) in connectors {
            let connector = dir.path().join(name);
            fs::create_dir_all(&connector).unwrap();
            fs::write(connector.join("status"), format!("{status}\n")).unwrap();
        }
        dir
    }

    /// A temporary directory, removed when dropped.
    mod tempdir {
        use std::path::{Path, PathBuf};
        use std::sync::atomic::{AtomicU32, Ordering};

        pub struct Dir(PathBuf);

        impl Dir {
            pub fn new() -> Self {
                static NEXT: AtomicU32 = AtomicU32::new(0);
                let path = std::env::temp_dir().join(format!(
                    "charge-bypass-mode-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                std::fs::create_dir_all(&path).unwrap();
                Dir(path)
            }

            pub fn path(&self) -> &Path {
                &self.0
            }
        }

        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    #[test]
    fn the_panel_alone_is_a_phone() {
        let dir = drm(&[
            ("card0-DSI-1", "connected"),
            ("card0-DP-1", "disconnected"),
            ("card0-Writeback-1", "unknown"),
        ]);
        assert_eq!(Mode::detect(dir.path()), Mode::Mobile);
    }

    #[test]
    fn a_monitor_makes_it_a_desk() {
        let dir = drm(&[("card0-DSI-1", "connected"), ("card0-DP-1", "connected")]);
        assert_eq!(Mode::detect(dir.path()), Mode::Desktop);
        let dir = drm(&[
            ("card0-DSI-1", "connected"),
            ("card0-HDMI-A-1", "connected"),
        ]);
        assert_eq!(Mode::detect(dir.path()), Mode::Desktop);
    }

    #[test]
    fn another_card_counts_too() {
        let dir = drm(&[("card0-DSI-1", "connected"), ("card1-DP-2", "connected")]);
        assert_eq!(Mode::detect(dir.path()), Mode::Desktop);
    }

    #[test]
    fn other_built_in_panels_are_not_monitors() {
        let dir = drm(&[("card0-eDP-1", "connected")]);
        assert_eq!(Mode::detect(dir.path()), Mode::Mobile);
        let dir = drm(&[("card0-LVDS-1", "connected")]);
        assert_eq!(Mode::detect(dir.path()), Mode::Mobile);
    }

    #[test]
    fn files_that_are_not_connectors_are_ignored() {
        let dir = drm(&[("card0-DSI-1", "connected"), ("version", "connected")]);
        fs::create_dir_all(dir.path().join("renderD128")).unwrap();
        fs::write(dir.path().join("renderD128/status"), "connected\n").unwrap();
        assert_eq!(Mode::detect(dir.path()), Mode::Mobile);
    }

    #[test]
    fn nothing_known_is_a_desk() {
        assert_eq!(Mode::detect(Path::new("/nonexistent/drm")), Mode::Desktop);
        assert_eq!(Mode::detect(drm(&[]).path()), Mode::Desktop);
    }

    #[test]
    fn the_names_are_the_ones_on_the_bus() {
        assert_eq!(Mode::Mobile.name(), "mobile");
        assert_eq!(Mode::Desktop.name(), "desktop");
    }
}
