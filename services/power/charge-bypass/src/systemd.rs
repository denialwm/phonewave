//! The units that systemd has active, for the rules that name a unit.
//!
//! Only the units that match the rules' patterns are asked for, so the
//! answer stays small however many units the phone has.

use zbus::blocking::Connection;
use zbus::zvariant::OwnedObjectPath;

/// The states of a unit that has been started and not stopped. A session
/// that is still starting counts, so the hold does not wait for it.
const OPEN: [&str; 3] = ["active", "activating", "reloading"];

/// One row of `ListUnitsByPatterns`: name, description, load state, active
/// state, sub state, followed unit, path, job id, job type, job path.
type Row = (
    String,
    String,
    String,
    String,
    String,
    String,
    OwnedObjectPath,
    u32,
    String,
    OwnedObjectPath,
);

/// A connection to systemd over the system bus.
pub struct Systemd {
    bus: Connection,
}

impl Systemd {
    pub fn connect() -> zbus::Result<Self> {
        Ok(Self {
            bus: Connection::system()?,
        })
    }

    /// The names of the units that match any of `patterns` (`*` and `?`, as
    /// in a shell) and are active. No patterns, no units: systemd would
    /// answer with every unit.
    pub fn active_units(&self, patterns: &[&str]) -> zbus::Result<Vec<String>> {
        if patterns.is_empty() {
            return Ok(Vec::new());
        }
        let reply = self.bus.call_method(
            Some("org.freedesktop.systemd1"),
            "/org/freedesktop/systemd1",
            Some("org.freedesktop.systemd1.Manager"),
            "ListUnitsByPatterns",
            &(OPEN.as_slice(), patterns),
        )?;
        let rows: Vec<Row> = reply.body().deserialize()?;
        Ok(rows.into_iter().map(|row| row.0).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs a system bus with systemd on it, which a build machine may not
    /// have: `cargo test -- --ignored`.
    #[test]
    #[ignore = "needs systemd on the system bus"]
    fn the_units_that_match_are_the_active_ones() {
        let systemd = Systemd::connect().unwrap();
        let units = systemd.active_units(&["dbus*.service"]).unwrap();
        assert!(units.iter().all(|u| crate::apps::glob("dbus*.service", u)));
        assert!(!units.is_empty());
        assert!(
            systemd
                .active_units(&["no-such-unit-*.service"])
                .unwrap()
                .is_empty()
        );
        assert!(systemd.active_units(&[]).unwrap().is_empty());
    }
}
