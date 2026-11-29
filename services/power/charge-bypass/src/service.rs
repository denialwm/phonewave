//! `org.chargebypass.Bypass1` on `/org/chargebypass`.
//!
//! Anyone can read it. A call that changes something asks polkit whether the
//! caller may, with the action [`ACTION`]. The calls only change the
//! [`Core`]; the daemon's loop is woken to apply them, and then tells the
//! clients what changed, as property changes.
//!
//! The properties are read from one [`View`], which is made again after
//! every change and every look, and [`View::properties`] is the one list of
//! their names and values that the change signal is made from.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::{Mutex, MutexGuard};

use zbus::message::Header;
use zbus::zvariant::{OwnedValue, Value};
use zbus::{Connection, interface};

use crate::apps::{self, Rule};
use crate::core::Core;
use crate::settings::{self, MAX_PATTERNS, MAX_TEXT, MAX_WINDOWS};
use crate::{Display, Override, Refused, Waiting};

pub const NAME: &str = "org.chargebypass";
pub const PATH: &str = "/org/chargebypass";
pub const INTERFACE: &str = "org.chargebypass.Bypass1";
/// What polkit is asked about, for every call that changes something.
pub const ACTION: &str = "org.chargebypass.configure";

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.chargebypass.Error")]
pub enum Error {
    #[zbus(error)]
    ZBus(zbus::Error),
    /// The master switch is off.
    Disabled(String),
    /// No charger is connected.
    Unplugged(String),
    InvalidArgs(String),
    NotAuthorized(String),
    Failed(String),
}

impl From<Refused> for Error {
    fn from(refused: Refused) -> Self {
        match refused {
            Refused::Disabled => Error::Disabled(
                "the master switch is off: turn it on before changing anything else".into(),
            ),
            Refused::Unplugged => Error::Unplugged(
                "no charger is connected: a manual switch lasts one connection".into(),
            ),
        }
    }
}

/// What wakes the daemon's loop.
pub enum Wake {
    /// Something changed: look again now.
    Look,
    /// Stop, and let the charge go.
    Stop,
}

/// What the interface and the daemon's loop share.
pub struct Shared {
    pub core: Mutex<Core>,
    pub wake: Sender<Wake>,
    /// Where the settings are kept.
    pub file: PathBuf,
    /// Where to look for launchers, after those of the users.
    pub launchers: Vec<PathBuf>,
    /// The directory of the home directories, whose `.local/share/applications`
    /// hold the launchers of each user.
    pub homes: PathBuf,
    /// Whether to ask polkit. Only a test on a session bus turns it off.
    pub polkit: bool,
    /// What the properties say now.
    pub view: Mutex<View>,
}

impl Shared {
    /// What the properties say, as of the last change or look.
    pub fn view(&self) -> MutexGuard<'_, View> {
        self.view.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Makes the view again from the core, and returns it.
    pub fn refresh(&self) -> View {
        let now = View::of(&self.core());
        self.view().clone_from(&now);
        now
    }

    pub fn core(&self) -> MutexGuard<'_, Core> {
        // A panic while the lock was held leaves the state as it was.
        self.core.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Where launchers are: each user's own first, as a user's entry
    /// replaces a system one of the same id.
    fn launcher_dirs(&self) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(&self.homes)
            .into_iter()
            .flatten()
            .flatten()
            .map(|home| home.path().join(".local/share/applications"))
            .collect();
        dirs.sort();
        dirs.extend(self.launchers.iter().cloned());
        dirs
    }

    fn save(&self, core: &Core) -> Result<(), Error> {
        core.settings().save(&self.file).map_err(|e| {
            Error::Failed(format!(
                "changed for now, but not saved to {}: {e}",
                self.file.display()
            ))
        })
    }

    /// Shows a change at once, and wakes the loop to apply it.
    fn look(&self) {
        self.refresh();
        let _ = self.wake.send(Wake::Look);
    }
}

/// A chosen app on the bus: name, units, programs and window app ids.
pub type AppRow = (String, Vec<String>, Vec<String>, Vec<String>);

/// What the properties say, in one piece.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    pub master: bool,
    pub floor: u8,
    pub charge_limit_enabled: bool,
    pub charge_limit: u8,
    pub margin: u8,
    pub manual: &'static str,
    pub state: &'static str,
    pub waiting_level: u8,
    pub plugged: bool,
    pub level: u8,
    pub open: Vec<String>,
    pub backstop: u8,
    pub mode: &'static str,
    pub apps: Vec<AppRow>,
}

impl View {
    #[must_use]
    pub fn of(core: &Core) -> Self {
        let config = core.config();
        let status = core.status();
        let (state, waiting_level) = match status.display {
            Display::Off => ("off", 0),
            Display::On => ("on", 0),
            Display::Waiting(Waiting::ForFloor(level)) => ("waiting-floor", level),
            Display::Waiting(Waiting::ForChargeLimit(level)) => ("waiting-charge-limit", level),
        };
        Self {
            master: config.master,
            floor: config.floor,
            charge_limit_enabled: config.charge_limit_enabled,
            charge_limit: config.charge_limit,
            margin: config.margin,
            manual: match core.manual() {
                Override::Automatic => "automatic",
                Override::On => "on",
                Override::Off => "off",
            },
            state,
            waiting_level,
            plugged: status.plugged,
            level: status.level,
            open: status.open.clone(),
            backstop: core.backstop(),
            mode: status.mode.name(),
            apps: core
                .apps()
                .iter()
                .map(|r| {
                    (
                        r.name.clone(),
                        r.units.clone(),
                        r.processes.clone(),
                        r.app_ids.clone(),
                    )
                })
                .collect(),
        }
    }

    /// Each property of the view, by its name on the bus. The change signal
    /// is made from this list, so a property missing here would never say
    /// that it changed: a test holds it to the interface.
    #[must_use]
    pub fn properties(&self) -> Vec<(&'static str, OwnedValue)> {
        fn value<'a>(value: impl Into<Value<'a>>) -> OwnedValue {
            value
                .into()
                .try_to_owned()
                .expect("the properties hold no file descriptors")
        }
        vec![
            ("Master", value(self.master)),
            ("Floor", value(self.floor)),
            ("ChargeLimitEnabled", value(self.charge_limit_enabled)),
            ("ChargeLimit", value(self.charge_limit)),
            ("Margin", value(self.margin)),
            ("Manual", value(self.manual)),
            ("State", value(self.state)),
            ("WaitingLevel", value(self.waiting_level)),
            ("Plugged", value(self.plugged)),
            ("Level", value(self.level)),
            ("OpenApps", value(self.open.clone())),
            ("Mode", value(self.mode)),
            ("Apps", value(self.apps.clone())),
            ("Backstop", value(self.backstop)),
        ]
    }

    /// The properties whose value differs from `before`'s.
    #[must_use]
    pub fn changed_since(&self, before: Option<&View>) -> Vec<(&'static str, OwnedValue)> {
        let old = before.map(View::properties).unwrap_or_default();
        self.properties()
            .into_iter()
            .filter(|(name, value)| !old.iter().any(|(n, v)| n == name && v == value))
            .collect()
    }
}

pub struct Bypass {
    pub shared: std::sync::Arc<Shared>,
}

impl Bypass {
    fn view(&self) -> MutexGuard<'_, View> {
        self.shared.view()
    }

    /// Asks polkit whether the caller may change things.
    async fn authorize(&self, connection: &Connection, header: &Header<'_>) -> Result<(), Error> {
        if !self.shared.polkit {
            return Ok(());
        }
        let sender = header
            .sender()
            .ok_or_else(|| Error::NotAuthorized("the call has no sender".into()))?;
        let subject = (
            "system-bus-name",
            HashMap::from([("name", Value::from(sender.as_str()))]),
        );
        let reply = connection
            .call_method(
                Some("org.freedesktop.PolicyKit1"),
                "/org/freedesktop/PolicyKit1/Authority",
                Some("org.freedesktop.PolicyKit1.Authority"),
                "CheckAuthorization",
                &(subject, ACTION, HashMap::<&str, &str>::new(), 0_u32, ""),
            )
            .await
            .map_err(|e| Error::NotAuthorized(format!("polkit did not answer: {e}")))?;
        let (authorized, _challenge, _details): (bool, bool, HashMap<String, String>) = reply
            .body()
            .deserialize()
            .map_err(|e| Error::NotAuthorized(format!("polkit answered badly: {e}")))?;
        if authorized {
            Ok(())
        } else {
            Err(Error::NotAuthorized(format!(
                "{sender} may not change the charging bypass ({ACTION})"
            )))
        }
    }

    /// Applies a change to the configuration, keeps it and wakes the loop.
    async fn configure(
        &self,
        connection: &Connection,
        header: &Header<'_>,
        change: impl FnOnce(&mut crate::Config),
    ) -> Result<(), Error> {
        self.authorize(connection, header).await?;
        {
            let mut core = self.shared.core();
            core.update(change)?;
            self.shared.save(&core)?;
        }
        self.shared.look();
        Ok(())
    }
}

#[interface(name = "org.chargebypass.Bypass1")]
impl Bypass {
    /// Nothing holds while this is off.
    #[zbus(property)]
    fn master(&self) -> bool {
        self.view().master
    }

    /// The level from which an open app or a manual ON holds.
    #[zbus(property)]
    fn floor(&self) -> u8 {
        self.view().floor
    }

    #[zbus(property)]
    fn charge_limit_enabled(&self) -> bool {
        self.view().charge_limit_enabled
    }

    #[zbus(property)]
    fn charge_limit(&self) -> u8 {
        self.view().charge_limit
    }

    #[zbus(property)]
    fn margin(&self) -> u8 {
        self.view().margin
    }

    /// `automatic`, `on` or `off`: what the manual switch says.
    #[zbus(property)]
    fn manual(&self) -> String {
        self.view().manual.to_string()
    }

    /// `off`, `waiting-floor`, `waiting-charge-limit` or `on`.
    #[zbus(property)]
    fn state(&self) -> String {
        self.view().state.to_string()
    }

    /// The level that a waiting bypass waits for, or 0.
    #[zbus(property)]
    fn waiting_level(&self) -> u8 {
        self.view().waiting_level
    }

    #[zbus(property)]
    fn plugged(&self) -> bool {
        self.view().plugged
    }

    #[zbus(property)]
    fn level(&self) -> u8 {
        self.view().level
    }

    /// The names of the chosen apps that are open.
    #[zbus(property)]
    fn open_apps(&self) -> Vec<String> {
        self.view().open.clone()
    }

    /// How the phone is used: `mobile` alone, `desktop` with a monitor.
    /// Alone, an app that has a window counts as open only while one of its
    /// windows is shown, when the window agent can tell.
    #[zbus(property)]
    fn mode(&self) -> String {
        self.view().mode.to_string()
    }

    /// The chosen apps: name, units, programs and window app ids.
    #[zbus(property)]
    fn apps(&self) -> Vec<AppRow> {
        self.view().apps.clone()
    }

    /// The kernel's own floor: the level below which it never holds.
    #[zbus(property)]
    fn backstop(&self) -> u8 {
        self.view().backstop
    }

    async fn set_master(
        &self,
        on: bool,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<(), Error> {
        self.configure(connection, &header, |c| c.master = on).await
    }

    async fn set_floor(
        &self,
        level: u8,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<(), Error> {
        self.configure(connection, &header, |c| c.floor = level)
            .await
    }

    async fn set_charge_limit_enabled(
        &self,
        on: bool,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<(), Error> {
        self.configure(connection, &header, |c| c.charge_limit_enabled = on)
            .await
    }

    async fn set_charge_limit(
        &self,
        level: u8,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<(), Error> {
        self.configure(connection, &header, |c| c.charge_limit = level)
            .await
    }

    async fn set_margin(
        &self,
        margin: u8,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<(), Error> {
        self.configure(connection, &header, |c| c.margin = margin)
            .await
    }

    /// The manual switch: ON holds from the floor, OFF never holds. Either
    /// lasts until [`Self::reset`], an unplug or the master switch.
    async fn set_manual(
        &self,
        on: bool,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<(), Error> {
        self.authorize(connection, &header).await?;
        self.shared.core().set_manual(on)?;
        self.shared.look();
        Ok(())
    }

    /// Back to automatic mode.
    async fn reset(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<(), Error> {
        self.authorize(connection, &header).await?;
        self.shared.core().reset();
        self.shared.look();
        Ok(())
    }

    /// Chooses an app by its ways of being seen, in place of the one with
    /// the same name.
    async fn add_app(
        &self,
        name: String,
        units: Vec<String>,
        processes: Vec<String>,
        app_ids: Vec<String>,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<(), Error> {
        self.authorize(connection, &header).await?;
        let rule = Rule {
            name,
            units,
            processes,
            app_ids,
        };
        if !settings::valid_rule(&rule) {
            return Err(Error::InvalidArgs(format!(
                "an app needs a name and at least one unit, program or window id, \
                 each of 1 to {MAX_TEXT} characters on one line, and at most \
                 {MAX_PATTERNS} of each kind"
            )));
        }
        self.add(rule)
    }

    /// Chooses an app by its launcher's desktop entry id, such as
    /// `org.example.Game`, and answers its name.
    async fn add_desktop_app(
        &self,
        id: String,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<String, Error> {
        self.authorize(connection, &header).await?;
        let dirs = self.shared.launcher_dirs();
        let dirs: Vec<&std::path::Path> = dirs.iter().map(PathBuf::as_path).collect();
        let rule = apps::launchers(&dirs)
            .into_iter()
            .find(|(known, _)| *known == id)
            .map(|(_, rule)| rule)
            .filter(settings::valid_rule)
            .ok_or_else(|| Error::InvalidArgs(format!("no launcher {id:?}")))?;
        let name = rule.name.clone();
        self.add(rule)?;
        Ok(name)
    }

    /// Stops watching an app. Whether there was one is the answer.
    async fn remove_app(
        &self,
        name: String,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<bool, Error> {
        self.authorize(connection, &header).await?;
        let removed = {
            let mut core = self.shared.core();
            let removed = core.remove_app(&name);
            if removed {
                self.shared.save(&core)?;
            }
            removed
        };
        self.shared.look();
        Ok(removed)
    }

    /// The launchers that can be chosen: id and name.
    fn list_launchers(&self) -> Vec<(String, String)> {
        let dirs = self.shared.launcher_dirs();
        let dirs: Vec<&std::path::Path> = dirs.iter().map(PathBuf::as_path).collect();
        apps::launchers(&dirs)
            .into_iter()
            .map(|(id, rule)| (id, rule.name))
            .collect()
    }

    /// For the agent in the user's session: the app id of each open window
    /// and whether it is shown. `shown_known` is false where the compositor
    /// only lists the windows, and then whether they are shown means nothing.
    /// Two windows of one app id are one app, shown when either is. They are
    /// forgotten when the caller leaves the bus.
    async fn set_windows(
        &self,
        windows: Vec<(String, bool)>,
        shown_known: bool,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<(), Error> {
        self.authorize(connection, &header).await?;
        if windows.len() > MAX_WINDOWS || !windows.iter().all(|(id, _)| settings::valid_text(id)) {
            return Err(Error::InvalidArgs(format!(
                "at most {MAX_WINDOWS} app ids, each of 1 to {MAX_TEXT} characters on one line"
            )));
        }
        let owner = header
            .sender()
            .ok_or_else(|| Error::InvalidArgs("the call has no sender".into()))?
            .to_string();
        self.shared.core().set_windows(&owner, windows, shown_known);
        self.shared.look();
        Ok(())
    }
}

impl Bypass {
    fn add(&self, rule: Rule) -> Result<(), Error> {
        {
            let mut core = self.shared.core();
            core.add_app(rule);
            self.shared.save(&core)?;
        }
        self.shared.look();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, mpsc};

    /// The interface, with nothing on disk behind it.
    fn bypass() -> Bypass {
        let core = Core::new(crate::settings::Settings::default(), 15);
        let (wake, _) = mpsc::channel();
        Bypass {
            shared: Arc::new(Shared {
                view: View::of(&core).into(),
                core: core.into(),
                wake,
                file: "/nonexistent/settings.conf".into(),
                launchers: Vec::new(),
                homes: "/nonexistent".into(),
                polkit: false,
            }),
        }
    }

    #[test]
    fn every_property_is_in_the_change_list() {
        let bypass = bypass();
        let mut xml = String::new();
        zbus::object_server::Interface::introspect_to_writer(&bypass, &mut xml, 0);
        let mut on_the_bus: Vec<&str> = xml
            .split("<property name=\"")
            .skip(1)
            .filter_map(|rest| rest.split('"').next())
            .collect();
        let mut listed: Vec<&str> = bypass
            .view()
            .properties()
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        on_the_bus.sort_unstable();
        listed.sort_unstable();
        assert_eq!(on_the_bus, listed);
    }

    #[test]
    fn only_what_changed_is_told() {
        let core = Core::new(crate::settings::Settings::default(), 15);
        let before = View::of(&core);
        assert_eq!(before.changed_since(None).len(), before.properties().len());
        assert!(before.changed_since(Some(&before)).is_empty());
        let mut after = before.clone();
        after.level = 42;
        let changed = after.changed_since(Some(&before));
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].0, "Level");
    }
}
